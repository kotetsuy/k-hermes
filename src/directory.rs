// Bind one chat to one directory. Only the Host resolves and approves paths.
use crate::ipc;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap, env, fs, io, os::unix::fs::MetadataExt,
    path::{Path, PathBuf}, thread, time::{Duration, Instant},
};

pub fn home() -> io::Result<PathBuf> {
    env::var_os("HOME").map(PathBuf::from).filter(|p|p.is_absolute())
        .ok_or_else(||io::Error::other("an absolute HOME is required"))
}

pub fn bridge() -> io::Result<PathBuf> {
    Ok(home()?.join(".local/state/khermes/bridge"))
}

pub fn config() -> io::Result<PathBuf> {
    Ok(home()?.join(".config/khermes/khermes.toml"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity(u64,u64);

impl Identity {
    pub fn read(root: &Path) -> io::Result<Self> {
        let m = fs::metadata(root)?;
        if !m.is_dir() || root.canonicalize()? != root {
            return Err(io::Error::other("workspace path changed"));
        }
        Ok(Self(m.dev(),m.ino()))
    }
}

#[derive(Debug)]
struct Entry {
    root: PathBuf,
    identity: Identity,
    state: &'static str,
    since: Instant,
}

#[derive(Debug,Default)]
pub struct Registry {
    allowed: Vec<(PathBuf,Identity)>,
    entries: BTreeMap<String,Entry>,
    protected: Vec<PathBuf>,
}

fn check_path(path:&Path) -> io::Result<()> {
    let text=path.to_str().ok_or_else(||io::Error::other("non UTF-8 path"))?;
    let home=home()?.canonicalize()?;
    if !path.is_absolute() || path.parent()==Some(Path::new("/")) || home.starts_with(path)
        || text.chars().any(char::is_control) || text.len()>4096 {
        return Err(io::Error::other("choose a dedicated project directory"));
    }
    Ok(())
}

impl Registry {
    pub fn parse(roots:&[Value])->io::Result<Self> {
        let mut registry=Self::default();
        for value in roots {
            let text=value.as_str().ok_or_else(||io::Error::other("invalid allowed root"))?;
            let path=match text.strip_prefix("~/") {
                Some(rest)=>home()?.join(rest),
                None=>PathBuf::from(text),
            };
            if !path.is_absolute(){return Err(io::Error::other("allowed roots must be absolute"))}
            let root=path.canonicalize()?;
            check_path(&root)?;
            registry.allowed.push((root.clone(),Identity::read(&root)?));
        }
        Ok(registry)
    }

    pub fn protect(&mut self, ipc:&Path) -> io::Result<()> {
        let home=home()?.canonicalize()?;
        self.protected=vec![ipc.canonicalize()?,env::current_exe()?,home.join(".config/khermes"),
            home.join(".ssh"),home.join(".aws"),home.join(".codex"),home.join(".local/bin")];
        Ok(())
    }

    pub fn open(&mut self, raw:&str) -> Result<Value,&'static str> {
        let root=PathBuf::from(raw);
        check_path(&root).map_err(|_|"invalid project directory")?;
        if self.protected.iter().any(|p|p.starts_with(&root) || root.starts_with(p)) {
            return Err("project overlaps a protected path");
        }
        let identity=Identity::read(&root).map_err(|_|"expected a canonical project directory")?;
        if let Some((id,e))=self.entries.iter().find(|(_,e)|e.root==root && e.identity==identity && e.state!="denied") {
            return Ok(json!({"id":id,"state":e.state}));
        }
        if self.entries.len()>=1024 {return Err("workspace registration limit reached")}
        let allowed=self.allowed.iter().any(|(base,original)| {
            root.starts_with(base) && Identity::read(base).ok().as_ref()==Some(original)
        });
        let id=ipc::nonce().map_err(|_|"cannot generate workspace id")?;
        let state=if allowed {"ready"} else {"pending"};
        if !allowed {
            eprintln!("Workspace request: {root:?}\nAllow this exact directory until Host exit? Within 120s enter allow {id} or deny {id}");
        }
        self.entries.insert(id.clone(),Entry{root,identity,state,since:Instant::now()});
        Ok(json!({"id":id,"state":state}))
    }

    pub fn status(&self,id:&str) -> Result<Value,&'static str> {
        let e=self.entries.get(id).ok_or("unknown workspace")?;
        Ok(json!({"id":id,"state":e.state}))
    }

    pub fn path(&self,id:&str)->Result<&Path,&'static str> {
        let e=self.entries.get(id).ok_or("workspace not registered; restart chat")?;
        if e.state!="ready" || Identity::read(&e.root).ok()!=Some(e.identity) {
            return Err("workspace not approved or changed");
        }
        Ok(&e.root)
    }

    pub fn tick(&mut self, decision:Option<&str>) {
        for (id,e) in &mut self.entries {
            if e.state!="pending" {continue}
            if e.since.elapsed()>=Duration::from_secs(120) || decision==Some(&format!("deny {id}")) {
                e.state="denied";
            } else if decision==Some(&format!("allow {id}")) {
                e.state="ready";
            } else { continue }
            eprintln!("Workspace {:?}: {}",e.root,e.state);
        }
    }
}

pub fn register(dir:&Path)->io::Result<String> {
    let cwd=env::current_dir()?.canonicalize()?;
    let mut reply=ipc::call(dir,&json!({"name":"workspace_open","arguments":{"path":cwd}}))?;
    let id=reply["id"].as_str().ok_or_else(||io::Error::other(reply.to_string()))?.to_owned();
    eprintln!("Workspace: {}",cwd.display());
    if reply["state"]=="pending" {
        eprintln!("Waiting for approval on Host: allow {id}");
        let start=Instant::now();
        while reply["state"]=="pending" && start.elapsed()<Duration::from_secs(125) {
            thread::sleep(Duration::from_millis(400));
            reply=ipc::call(dir,&json!({"name":"workspace_status","arguments":{"id":id}}))?;
        }
    }
    if reply["state"]!="ready" {return Err(io::Error::other("workspace denied, expired or Host restarted"))}
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root=env::temp_dir().join(ipc::nonce().unwrap());
            fs::create_dir(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }
        fn sub(&self, rel:&str) -> PathBuf {
            let p=self.0.join(rel);
            fs::create_dir_all(&p).unwrap();
            p
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn same_basename_has_different_bindings() {
        let tmp=Temp::new();
        let mut reg=Registry::parse(&[json!(tmp.sub("projects"))]).unwrap();
        let a=tmp.sub("projects/one/demo");
        let b=tmp.sub("projects/two/demo");
        let first=reg.open(a.to_str().unwrap()).unwrap();
        let second=reg.open(b.to_str().unwrap()).unwrap();
        assert_ne!(first["id"],second["id"]);
        assert_eq!(reg.path(first["id"].as_str().unwrap()).unwrap(),a);
        assert_eq!(reg.path(second["id"].as_str().unwrap()).unwrap(),b);
        let neighbor=tmp.sub("projects-old/demo");
        assert_eq!(reg.open(neighbor.to_str().unwrap()).unwrap()["state"],"pending");
    }

    #[test]
    fn outside_requires_exact_approval_and_expires() {
        let tmp=Temp::new();
        let mut reg=Registry::default();
        let a=tmp.sub("demo");
        let opened=reg.open(a.to_str().unwrap()).unwrap();
        let id=opened["id"].as_str().unwrap();
        assert!(reg.path(id).is_err());
        reg.tick(Some(&format!("allow {id}")));
        assert_eq!(reg.open(a.to_str().unwrap()).unwrap()["id"],id);
        assert_eq!(reg.path(id).unwrap(),a);
        let child=tmp.sub("demo/child");
        let nested=reg.open(child.to_str().unwrap()).unwrap();
        let other=nested["id"].as_str().unwrap();
        assert_eq!(nested["state"],"pending");
        reg.entries.get_mut(other).unwrap().since-=Duration::from_secs(121);
        reg.tick(Some(&format!("allow {other}")));
        assert!(reg.path(other).is_err());
        assert_eq!(reg.status(other).unwrap()["state"],"denied");
        fs::rename(&a,tmp.0.join("old")).unwrap();
        tmp.sub("demo");
        assert!(reg.path(id).is_err());
        assert_eq!(reg.open(a.to_str().unwrap()).unwrap()["state"],"pending");
    }

    #[test]
    fn protected_paths_and_unresolved_symlinks_are_rejected() {
        let tmp=Temp::new();
        let ipc=tmp.sub("ipc");
        let mut reg=Registry::parse(&[json!(tmp.0)]).unwrap();
        reg.protect(&ipc).unwrap();
        for path in [&ipc,&tmp.0,&home().unwrap()] {
            assert!(reg.open(path.to_str().unwrap()).is_err());
        }
        let outside=Temp::new();
        let link=tmp.0.join("link");
        std::os::unix::fs::symlink(&outside.0,&link).unwrap();
        assert!(reg.open(link.to_str().unwrap()).is_err());
        assert_eq!(reg.open(outside.0.to_str().unwrap()).unwrap()["state"],"pending");
    }
}
