// One directory per Host lifetime. Old requests are never scanned on restart.
use serde_json::Value;
use std::{fs,io::{self,Read,Write},os::unix::fs::{DirBuilderExt,MetadataExt,OpenOptionsExt},
    path::{Path,PathBuf},thread,time::{Duration,Instant}};

pub fn nonce()->io::Result<String>{
    let mut bytes=[0;16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}",u128::from_be_bytes(bytes)))
}

pub fn check(dir:&Path)->io::Result<()> {
    let meta=dir.symlink_metadata()?;
    if !meta.is_dir() || meta.mode()&0o077!=0 || meta.uid()!=unsafe{libc::geteuid()} {
        return Err(io::Error::other("use an owner-only directory (0700)"))
    }
    Ok(())
}

fn publish(path:&Path,data:&str)->io::Result<()> {
    let tmp=path.with_extension(nonce()?);
    let mut file=fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&tmp)?;
    file.write_all(data.as_bytes())?;
    fs::rename(tmp,path)
}

pub fn load(path:&Path)->io::Result<String>{
    let file=fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file(){return Err(io::Error::other("file required"))}
    let mut buf=String::new();
    file.take(65537).read_to_string(&mut buf)?;
    if buf.len()>65536{return Err(io::Error::other("oversize request"))}
    Ok(buf)
}

fn valid(id:&str)->bool {id.len()==32 && id.bytes().all(|b|b.is_ascii_hexdigit())}

pub struct Session {
    dir:PathBuf,
    marker:PathBuf,
    _lock:fs::File
}
impl Session {
    pub fn start(base:&Path)->io::Result<Self>{
        check(base)?;
        let lock=fs::File::open(base)?;
        lock.try_lock().map_err(|_|io::Error::other("Host already running"))?;
        let marker=base.join("host.session");
        let id=nonce()?;
        let dir=base.join(&id);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        publish(&marker,&id)?;
        Ok(Self{dir,marker,_lock:lock})
    }
    pub fn poll(&self,mut handle:impl FnMut(Value)->Value)->io::Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let path=entry?.path();
            if path.extension().and_then(|x|x.to_str())!=Some("req") ||
                !path.file_stem().and_then(|x|x.to_str()).is_some_and(valid) {continue}
            let data=load(&path);
            if fs::remove_file(&path).is_err(){continue}
            if let Some(req)=data.ok().and_then(|s|serde_json::from_str(&s).ok()){
                let reply=handle(req);
                publish(&path.with_extension("res"),&reply.to_string())?;
            }
            break
        }
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self){
        let _=fs::remove_file(&self.marker);
        let _=fs::remove_dir(&self.dir);
        let _ = self._lock.unlock();
    }
}

pub fn call(base:&Path,req:&Value)->io::Result<Value>{
    check(base)?;
    let session=load(&base.join("host.session"))?;
    if !valid(&session){return Err(io::Error::other("invalid session"))}
    let dir=base.join(session);
    check(&dir)?;
    let request=dir.join(nonce()?).with_extension("req");
    let reply=request.with_extension("res");
    publish(&request,&req.to_string())?;
    let start=Instant::now();
    while start.elapsed()<Duration::from_secs(4){
        if reply.exists() {
            let data=load(&reply);
            fs::remove_file(reply)?;
            return Ok(serde_json::from_str(&data?)?)
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _=fs::remove_file(request);
    Err(io::ErrorKind::TimedOut.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_does_not_replay_old_requests() {
        let base = std::env::temp_dir().join(nonce().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
        let old = Session::start(&base).unwrap();
        let pending = old.dir.join(nonce().unwrap()).with_extension("req");
        publish(&pending, "{}").unwrap();
        drop(old);
        let fresh = Session::start(&base).unwrap();
        fresh.poll(|_| panic!("stale request")).unwrap();
        drop(fresh);
        fs::remove_dir_all(base).unwrap();
    }
}
