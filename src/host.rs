use crate::{approval::Policy,backend,protocol};
use serde_json::{json,Value};
use std::{io::{self,Read},
    process::{Child,Command,Stdio},sync::mpsc,thread,time::{Duration,Instant,SystemTime,UNIX_EPOCH}};

struct Task {
    request:String, id:String, profile:String, timeout:u64,
    approval: &'static str,
    state:&'static str, since:Instant, result:Value
}
impl Task {
    fn view(&self)->Value {
        json!({"task_id":self.id,"request_id":self.request,"profile":self.profile,
            "timeout_sec":self.timeout,"approval":self.approval,"state":self.state,"result":self.result})
    }
    fn transition(&mut self,state:&'static str) {
        self.state=state;
        self.since=Instant::now();
        eprintln!("{} {}",SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),self.view());
    }
}
#[derive(Default)]
struct Queue {
    policy: Policy,
    tasks:Vec<Task>,
    child:Option<Child>
}

fn valid(s:&str)->bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b|b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
impl Queue {
    fn call(&mut self,req:&Value)->Result<Value,&'static str>{
        let empty=json!({});
        let args=req.get("arguments").unwrap_or(&empty);
        let map=args.as_object().ok_or("object required")?;
        let name=req["name"].as_str().ok_or("missing tool")?;
        match name {
            "host_capabilities" if map.is_empty()=>{
                let mut caps = backend::capabilities();
                caps["auto_approve"] = json!(self.policy.profiles);
                caps["max_timeout_sec"] = json!(self.policy.timeout);
                Ok(caps)
            }
            "host_status"|"host_cancel" if map.len()==1=>{
                let id=args["task_id"].as_str().ok_or("missing task_id")?;
                let task=self.tasks.iter_mut().find(|t|t.id==id).ok_or("unknown task")?;
                if name=="host_cancel" {
                    match task.state {
                        "running"=>{stop(&mut self.child)?;task.transition("cancelled")}
                        "queued"|"awaiting_approval"=>task.transition("cancelled"),
                        _=>()
                    }
                }
                Ok(task.view())
            }
            "host_execute"|"host_benchmark"=>{
                if map.keys().any(|k|!matches!(k.as_str(),"request_id"|"profile"|"timeout_sec")) {
                    return Err("unexpected argument")
                }
                let request=args["request_id"].as_str().filter(|s|valid(s)).ok_or("invalid request_id")?;
                let profile=if name=="host_execute" {"cpu-smoke"} else {"hip-benchmark"};
                if args["profile"]!=profile {return Err("profile not allowed")}
                let timeout=match map.get("timeout_sec") {
                    None => 30.min(self.policy.timeout),
                    Some(v) => v.as_u64().filter(|x|(1..=self.policy.timeout).contains(x))
                        .ok_or("timeout exceeds Host limits")?
                };
                if let Some(t)=self.tasks.iter().find(|t|t.request==request) {
                    if t.profile!=profile || t.timeout!=timeout {return Err("request_id conflict")}
                    return Ok(t.view())
                }
                if self.tasks.len()>=1024 {return Err("session task limit reached")}
                let mut random=[0u8;8];
                std::fs::File::open("/dev/urandom").and_then(|mut f|f.read_exact(&mut random)).map_err(|_|"random id failed")?;
                let mut task=Task{request:request.into(),id:format!("{:016x}",u64::from_be_bytes(random)),
                    profile:profile.into(),timeout,
                    approval: if self.policy.profiles.contains(profile) {"allowlist"} else {"manual"},
                    state:"queued",since:Instant::now(),result:Value::Null};
                task.transition("queued");
                let result=task.view();
                self.tasks.push(task);
                Ok(result)
            }
            _=>Err("unknown tool or invalid arguments")
        }
    }

    fn tick(&mut self,decision:Option<String>)->io::Result<()> {
        let Some(t)=self.tasks.iter_mut().find(|t|matches!(t.state,"queued"|"awaiting_approval"|"running")) else {return Ok(())};
        match t.state {
            "queued" if t.approval == "allowlist" => start(t, &mut self.child)?,
            "queued"=>{
                t.transition("awaiting_approval");
                eprintln!("Within 60s enter approve {} or deny {}",t.id,t.id);
            }
            "awaiting_approval"=>{
                if t.since.elapsed()>=Duration::from_secs(60) {
                    t.result=json!({"error":"approval expired"});
                    t.transition("timed_out");
                } else if let Some(line)=decision {
                    if line.trim()==format!("deny {}",t.id) {
                        t.result=json!({"error":"denied"});
                        t.transition("cancelled");
                    } else if line.trim()==format!("approve {}",t.id) {
                        start(t, &mut self.child)?;
                    }
                }
            }
            "running"=>{
                if let Some(status)=self.child.as_mut().unwrap().try_wait()? {
                    let output=self.child.take().unwrap().stdout.unwrap().take(4096);
                    t.result=serde_json::from_reader(output).unwrap_or(json!({"error":"worker interrupted"}));
                    t.transition(if status.success() && t.result.get("error").is_none() {"succeeded"}
                        else if status.code().is_none() {"interrupted"} else {"failed"});
                } else if t.since.elapsed()>=Duration::from_secs(t.timeout) {
                    stop(&mut self.child).map_err(io::Error::other)?;
                    t.transition("timed_out");
                }
            }
            _=>unreachable!()
        }
        Ok(())
    }
}
fn start(t: &mut Task, slot: &mut Option<Child>) -> io::Result<()> {
    // On Linux keep using the exact running Host binary across rebuilds.
    #[cfg(target_os="linux")]
    let mut cmd = Command::new("/proc/self/exe");
    #[cfg(not(target_os="linux"))]
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["run",&t.profile]).env_clear().current_dir("/")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(target_os="linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent=std::process::id();
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG,libc::SIGKILL)!=0 ||
                    libc::getppid() as u32 != parent {return Err(io::Error::other("lost host"))}
                Ok(())
            });
        }
    }
    match cmd.spawn() {
        Ok(child)=>{*slot=Some(child);t.transition("running")}
        Err(_)=>{t.result=json!({"error":"worker spawn failed"});t.transition("failed")}
    }
    Ok(())
}

fn stop(slot:&mut Option<Child>)->Result<(),&'static str> {
    if let Some(child)=slot {
        child.kill().map_err(|_|"kill failed")?;
        child.wait().map_err(|_|"wait failed")?;
        *slot=None;
    }
    Ok(())
}
impl Drop for Queue {
    fn drop(&mut self){let _=stop(&mut self.child);}
}

pub fn serve(dir:&str, policy: Policy)->io::Result<()> {
    let session=crate::ipc::Session::start(std::path::Path::new(dir))?;
    let (tx,rx)=mpsc::sync_channel(8);
    thread::spawn(move || {
        let mut stdin=io::stdin().lock();
        while let Ok(Some(line))=protocol::read(&mut stdin) {
            if tx.send(line).is_err(){break}
        }
    });
    eprintln!("Host ready at {dir} | auto_approve={:?} max_timeout_sec={}", policy.profiles, policy.timeout);
    let mut queue=Queue { policy, tasks: Vec::new(), child: None };
    loop {
        let decision=match rx.try_recv(){
            Ok(s)=>Some(s),Err(mpsc::TryRecvError::Empty)=>None,Err(_)=>break
        };
        queue.tick(decision)?;
        session.poll(|req|queue.call(&req).unwrap_or_else(|e|json!({"error":e})))?;
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue()->Queue{
        let mut q=Queue::default();
        q.call(&json!({"name":"host_execute","arguments":{"request_id":"test","profile":"cpu-smoke"}})).unwrap();
        q.tick(None).unwrap();
        q
    }
    #[test]
    fn expired_approval_cannot_start(){
        let mut q=queue();
        q.tasks[0].since-=Duration::from_secs(61);
        q.tick(Some(format!("approve {}",q.tasks[0].id))).unwrap();
        assert_eq!(q.tasks[0].state,"timed_out");
        assert!(q.child.is_none());
    }
    #[test]
    fn running_timeout_and_cancel_reap_worker(){
        for cancel in [true,false] {
            let mut q=queue();
            q.child=Some(Command::new("sleep").arg("10").spawn().unwrap());
            q.tasks[0].transition("running");
            if cancel {
                q.call(&json!({"name":"host_cancel","arguments":{"task_id":q.tasks[0].id}})).unwrap();
                assert_eq!(q.tasks[0].state,"cancelled");
            } else {
                q.tasks[0].since-=Duration::from_secs(31);
                q.tick(None).unwrap();
                assert_eq!(q.tasks[0].state,"timed_out");
            }
            assert!(q.child.is_none());
        }
    }
}
