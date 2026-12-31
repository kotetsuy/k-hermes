// Free-form tasks are disabled unless the Host explicitly names workspaces.
use crate::directory::{Registry,Identity};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, path::{Path, PathBuf}};

#[derive(Debug, Default)]
pub struct Settings {
    pub registry: Option<Registry>,
    pub roots: BTreeMap<String,PathBuf>,
    read: String,
    write: String,
    gpu: String,
    xcode: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub workspace: String,
    pub root: PathBuf,
    pub identity: Identity,
    pub prompt: String,
    pub write: bool,
    pub gpu: bool,
    pub xcode: bool,
    pub develop: bool,
    pub parent: Option<String>,
    pub context: String,
    pub manual: bool,
}

impl Settings {
    pub fn parse(config: &Value) -> io::Result<Self> {
        if config.get("workspace").is_none() && config.get("permissions").is_none() {
            return Ok(Self::default());
        }
        let bad = ||io::Error::other("invalid workspace or permissions in Host config");
        let table = config["workspace"].as_object().ok_or_else(bad)?;
        let mut s = Self::default();
        let roots = if table.get("mode").is_some_and(|v|v=="current_directory") {
            let allowed=table.get("allowed_roots").and_then(Value::as_array).ok_or_else(bad)?;
            if table.len()!=2 || allowed.len()>32 {return Err(bad())}
            s.registry=Some(Registry::parse(allowed)?);
            &[][..]
        } else {
            let list=table.get("roots").and_then(Value::as_array).ok_or_else(bad)?;
            if table.len()!=1 || list.is_empty() || list.len()>32 { return Err(bad()); }
            list.as_slice()
        };
        for value in roots {
            let name = value.as_str().ok_or_else(bad)?;
            let path = if let Some(rest) = name.strip_prefix("~/") {
                PathBuf::from(std::env::var_os("HOME").ok_or_else(bad)?).join(rest)
            } else { PathBuf::from(name) };
            if !path.is_absolute() { return Err(bad()); }
            let path = path.canonicalize()?;
            if !path.is_dir() || path.parent() == Some(Path::new("/")) ||
                std::env::var_os("HOME").is_some_and(|h| path == PathBuf::from(h)) {
                return Err(bad());
            }
            let key = path.file_name().and_then(|k|k.to_str()).ok_or_else(bad)?.to_owned();
            if key.len()>128 || key.chars().any(char::is_control) || s.roots.insert(key,path).is_some() {
                return Err(bad());
            }
        }
        let perms = config["permissions"].as_object().ok_or_else(bad)?;
        for (key,value) in perms {
            match key.as_str() {
                "workspace_read" | "workspace_write" | "gpu" if matches!(value.as_str(),Some("allow"|"ask"|"deny")) => (),
                "xcode" if value=="ask" || value=="deny" => (),
                "network" | "sudo" | "package_install" if value=="deny" => (),
                _ => return Err(bad()),
            }
        }
        let get = |k:&str| perms.get(k).and_then(Value::as_str).unwrap_or("deny").to_owned();
        s.xcode = cfg!(target_os="macos") && get("xcode")=="ask";
        s.read = get("workspace_read");
        s.write = get("workspace_write");
        s.gpu = if cfg!(target_os="linux") { get("gpu") } else { "deny".into() };
        Ok(s)
    }

    pub fn describe(&self) -> Value {
        json!({"mode":if self.registry.is_some() {"current_directory"} else {"fixed"},
            "workspaces":self.roots.keys().collect::<Vec<_>>(),
            "develop":if !matches!(self.write.as_str(),"allow"|"ask") || !matches!(self.read.as_str(),"allow"|"ask") {"deny"} else {"ask"},
            "permissions":{"workspace_read":self.read,"workspace_write":self.write,
                "xcode":if self.xcode {"ask"} else {"deny"},"gpu":self.gpu,"network":"deny","sudo":"deny"}})
    }

    pub fn validate_paths(&mut self, ipc: &Path) -> io::Result<()> {
        if let Some(registry)=&mut self.registry {registry.protect(ipc)?;}
        let ipc = ipc.canonicalize()?;
        for root in self.roots.values() {
            if ipc.starts_with(root) || root.starts_with(&ipc) || std::env::current_exe()?.starts_with(root) {
                return Err(io::Error::other("use a dedicated workspace outside Host binaries and IPC"));
            }
        }
        Ok(())
    }

    pub fn new_job(&self, args: &Value, bound: Option<&Path>) -> Result<Job,&'static str> {
        let name = args["workspace"].as_str().ok_or("missing workspace")?;
        let root = match bound {
            Some(path) if name=="current" => path,
            Some(_) => return Err("workspace is fixed to the launch directory"),
            None => self.roots.get(name).ok_or("workspace not enabled by Host")?.as_path(),
        };
        let identity=Identity::read(root).map_err(|_|"workspace changed")?;
        let name=root.file_name().and_then(|n|n.to_str()).ok_or("invalid directory name")?;
        let mut write = false;
        let mut xcode = false;
        let mut develop = false;
        let mut gpu = false;
        if let Some(value) = args.get("capabilities") {
            for cap in value.as_array().ok_or("invalid capabilities")? {
                match cap.as_str() {
                    Some("workspace_write") if !write => write=true,
                    Some("develop") if !develop => develop=true,
                    Some("xcode") if !xcode => xcode=true,
                    Some("gpu") if !gpu => gpu=true,
                    _ => return Err("unsupported or duplicate capability"),
                }
            }
        }
        if xcode && (!self.xcode || !write) {
            return Err("Xcode requires macOS, permissions.xcode=ask and workspace_write");
        }
        if develop && (!write || gpu || xcode) {
            return Err("develop requires workspace_write without gpu or xcode");
        }
        let mut manual = xcode || develop;
        for (requested,rule) in [(true,&self.read),(write,&self.write),(gpu,&self.gpu)] {
            if requested {
                match rule.as_str() {
                    "allow" => (),
                    "ask" => manual=true,
                    _ => return Err("capability denied by Host"),
                }
            }
        }
        Ok(Job {workspace:name.into(),root:root.to_owned(),identity,prompt:prompt(args)?,write,gpu,xcode,develop,
            manual,parent:None,context:String::new()})
    }
}

pub fn prompt(args:&Value) -> Result<String,&'static str> {
    let s = args["task"].as_str().ok_or("missing task")?;
    if s.trim().is_empty() || s.len()>4096 ||
        s.chars().any(|c| c.is_control() && c!='\n' && c!='\t') {
        return Err("invalid task (1..4096 UTF-8 bytes)");
    }
    Ok(s.to_owned())
}

impl Job {
    pub fn view(&self) -> Value {
        json!({"workspace":self.workspace,"directory":self.root,"task":self.prompt,"workspace_write":self.write,
            "develop":self.develop,"xcode":self.xcode,"gpu":self.gpu,"parent_task_id":self.parent})
    }

    pub fn check_root(&self) -> io::Result<()> {
        if Identity::read(&self.root)?!=self.identity {
            return Err(io::Error::other("workspace changed"));
        }
        Ok(())
    }
}

#[cfg(all(test, target_os="macos"))]
#[test]
fn xcode_requires_explicit_policy_write_and_manual_approval() {
    let root = std::env::current_dir().unwrap();
    let mut config = json!({"workspace":{"roots":[root]},
        "permissions":{"workspace_read":"allow","workspace_write":"allow"}});
    let mut args = json!({"workspace":root.file_name().unwrap().to_str().unwrap(),
        "task":"build","capabilities":["workspace_write","xcode"]});
    assert!(Settings::parse(&config).unwrap().new_job(&args,None).is_err());
    config["permissions"]["xcode"]=json!("allow");
    assert!(Settings::parse(&config).is_err());
    config["permissions"]["xcode"]=json!("ask");
    let settings=Settings::parse(&config).unwrap();
    let job=settings.new_job(&args,None).unwrap();
    assert!(job.manual && job.xcode);
    args["capabilities"]=json!(["xcode"]);
    assert!(settings.new_job(&args,None).is_err());
}

#[test]
fn development_always_requires_write_and_manual_approval() {
    let root = std::env::current_dir().unwrap();
    let mut config = json!({"workspace":{"roots":[root]},
        "permissions":{"workspace_read":"allow","workspace_write":"allow","gpu":"allow"}});
    let mut args = json!({"workspace":root.file_name().unwrap().to_str().unwrap(),
        "task":"add tests","capabilities":["workspace_write","develop"]});
    let settings = Settings::parse(&config).unwrap();
    let job = settings.new_job(&args, None).unwrap();
    assert!(job.develop && job.write && job.manual && !job.gpu);
    config["permissions"]["workspace_write"] = json!("deny");
    assert!(Settings::parse(&config).unwrap().new_job(&args, None).is_err());
    for caps in [json!(["develop"]), json!(["develop","workspace_write","gpu"]),
                 json!(["workspace_write","develop","develop"])] {
        args["capabilities"] = caps;
        assert!(settings.new_job(&args, None).is_err());
    }
}
