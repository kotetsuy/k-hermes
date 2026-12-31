use crate::{approval::Policy,backend,executor::Run,jobs::Job,protocol};
use std::os::unix::process::CommandExt;
use serde_json::{json,Value};
use std::{io::{self,Read},
    process::{Child,Command,Stdio},sync::mpsc,thread,time::{Duration,Instant,SystemTime,UNIX_EPOCH}};

struct Task {
    request:String, id:String, profile:String, timeout:u64,
    job: Option<Job>,
    binding: Option<String>,
    approval: &'static str,
    state:&'static str, since:Instant, result:Value
}
impl Task {
    fn view(&self)->Value {
        json!({"job":self.job.as_ref().map(Job::view),"task_id":self.id,"request_id":self.request,"profile":self.profile,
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
    benchmarks: Option<crate::run_state::Native>,
    storage_error: Option<io::Error>,
    tasks:Vec<Task>,
    run: Option<Run>,
    child:Option<Child>
}

fn valid(s:&str)->bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b|b.is_ascii_alphanumeric() || b"_-".contains(&b))
}
impl Queue {
    fn call(&mut self,req:&Value)->Result<Value,&'static str>{
        if req.get("mock").is_some(){return Err("mock-mcp requires mock-host")}
        let empty=json!({});
        let args=req.get("arguments").unwrap_or(&empty);
        let map=args.as_object().ok_or("object required")?;
        let name=req["name"].as_str().ok_or("missing tool")?;
        let binding=req.get("binding").map(|v|v.as_str().ok_or("invalid binding")).transpose()?;
        if matches!(name,"workspace_open"|"workspace_status") {
            let registry=self.policy.jobs.registry.as_mut().ok_or("Host uses fixed workspaces")?;
            return if name=="workspace_open" {
                registry.open(args["path"].as_str().ok_or("missing path")?)
            } else {
                registry.status(args["id"].as_str().ok_or("missing id")?)
            }
        }
        let bound=match (&self.policy.jobs.registry,binding) {
            (Some(registry),Some(id))=>Some(registry.path(id)?),
            (None,Some(_))=>return Err("Host uses fixed workspaces"),
            (Some(_),None) if matches!(name,"host_task"|"host_continue")=>return Err("start khermes chat from a project directory"),
            _=>None,
        };
        let scope=bound.map(|p|p.to_str().ok_or("invalid workspace path")).transpose()?;
        let persistent=name=="host_benchmark" && ["version","run_id","commit"].iter().any(|k|map.contains_key(*k));
        let lookup=matches!(name,"host_status"|"host_result"|"host_cancel"|"host_exhaust")
            && map.len()==1 && args["task_id"].as_str().is_some_and(|id|id.len()==32);
        if let Some(native)=&mut self.benchmarks {
            if persistent || lookup {
                if persistent && self.tasks.iter().any(|t|args["request_id"]==t.request) {
                    return Err("request_id conflict")
                }
                return native.call(req,scope,self.policy.timeout).map_err(|e|{
                    self.storage_error=Some(e);
                    "benchmark storage or worker failure"
                });
            }
            if matches!(name,"host_execute"|"host_benchmark"|"host_task"|"host_continue")
                && args["request_id"].as_str().is_some_and(|id|native.has_request(id)){
                return Err("request_id conflict")
            }
        }
        match name {
            "host_capabilities" if map.is_empty()=>{
                let mut caps = backend::capabilities();
                if let Some(native)=&self.benchmarks {
                    caps["benchmark"]=native.capabilities(scope);
                }
                caps["auto_approve"] = json!(self.policy.profiles);
                caps["host_tasks"] = self.policy.jobs.describe();
                if let Some(root)=bound {
                    caps["host_tasks"]["workspaces"]=json!(["current"]);
                    caps["host_tasks"]["directory"]=json!(root);
                }
                caps["max_timeout_sec"] = json!(self.policy.timeout);
                Ok(caps)
            }
            "host_status"|"host_result"|"host_cancel" if map.len()==1=>{
                let id=args["task_id"].as_str().ok_or("missing task_id")?;
                let task=self.tasks.iter_mut().find(|t|t.id==id && t.binding.as_deref()==binding).ok_or("unknown task")?;
                if name=="host_cancel" {
                    match task.state {
                        "running"=>{stop(&mut self.child)?;self.run=None;task.transition("cancelled")}
                        "queued"|"awaiting_approval"=>task.transition("cancelled"),
                        _=>()
                    }
                }
                Ok(task.view())
            }
            "host_execute"|"host_benchmark"|"host_task"|"host_continue"=>{
                let allowed = |key:&str| match key {
                    "request_id"|"timeout_sec" => true,
                    "profile" => matches!(name,"host_execute"|"host_benchmark"),
                    "task" => matches!(name,"host_task"|"host_continue"),
                    "workspace"|"capabilities" => name=="host_task",
                    "task_id" => name=="host_continue",
                    _ => false,
                };
                if !map.keys().all(|k|allowed(k)) {return Err("unexpected argument")}
                let job = match name {
                    "host_task" => Some(self.policy.jobs.new_job(args,bound)?),
                    "host_continue" => {
                        let prior=args["task_id"].as_str().ok_or("missing task_id")?;
                        let previous=self.tasks.iter().find(|t|t.id==prior && t.binding.as_deref()==binding && t.state=="succeeded")
                            .ok_or("need a successful Host task in this session")?;
                        let mut job=previous.job.clone().ok_or("cannot continue a fixed test")?;
                        if job.develop {return Err("start a new development task from the intended HEAD")}
                        job.parent=Some(prior.into());
                        job.context=format!("{}\n{}",job.prompt,previous.result["report"].as_str().unwrap_or(""));
                        job.prompt=crate::jobs::prompt(args)?;
                        Some(job)
                    }
                    _=>None,
                };
                let request=args["request_id"].as_str().filter(|s|valid(s)).ok_or("invalid request_id")?;
                let profile=if job.is_some() {"codex"} else if name=="host_execute" {"cpu-smoke"} else if cfg!(target_os="macos") && args["profile"]=="metal-copy" {"metal-copy"}
                    else {"hip-benchmark"};
                if job.is_none() && args["profile"]!=profile {return Err("profile not allowed")}
                if !cfg!(target_os="linux") && profile=="hip-benchmark" {
                    return Err("HIP requires Linux with ROCm");
                }
                let limit=if job.is_some() {self.policy.timeout} else {self.policy.timeout.min(600)};
                let timeout=match map.get("timeout_sec") {
                    None => if job.is_some() {limit} else {30.min(limit)},
                    Some(v) => v.as_u64().filter(|x|(1..=limit).contains(x))
                        .ok_or("timeout exceeds Host limits")?
                };
                if let Some(t)=self.tasks.iter().find(|t|t.request==request && t.binding.as_deref()==binding) {
                    if t.profile!=profile || t.timeout!=timeout || t.job!=job {return Err("request_id conflict")}
                    return Ok(t.view())
                }
                if self.tasks.len()>=1024 {return Err("session task limit reached")}
                let mut random=[0u8;8];
                std::fs::File::open("/dev/urandom").and_then(|mut f|f.read_exact(&mut random)).map_err(|_|"random id failed")?;
                let mut task=Task{request:request.into(),id:format!("{:016x}",u64::from_be_bytes(random)),
                    profile:profile.into(),timeout,
                    approval: match &job {
                        _ if req["manual_only"]==true => "manual",
                        Some(j) if !j.manual => "workspace_policy",
                        None if self.policy.profiles.contains(profile) => "allowlist",
                        _ => "manual",
                    },
                    job,binding:binding.map(str::to_owned),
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
        if let Some(registry)=&mut self.policy.jobs.registry {
            registry.tick(decision.as_deref().map(str::trim));
        }
        let next=self.tasks.iter_mut().find(|t|matches!(t.state,"queued"|"awaiting_approval"|"running"));
        if let Some(native)=&mut self.benchmarks {
            if next.as_ref().is_none_or(|t|t.state=="queued") && native.precedes(next.as_ref().map(|t|t.since)) {
                return native.tick(decision.as_deref().map(str::trim))
            }
        }
        let Some(t)=next else {return Ok(())};
        match t.state {
            "queued" if matches!(t.approval,"allowlist"|"workspace_policy") => start(t, &mut self.child, &mut self.run)?,
            "queued"=>{
                t.transition("awaiting_approval");
                if t.job.as_ref().is_some_and(|job|job.develop) {
                    eprintln!("自動開発: 信頼できる Git リポジトリのみ承認してください。Host 権限で Git 操作と worktree 作成を行い、選択した Rust ソースを Codex に送信します。Sub 最大8体、テストは隔離実行、元のブランチは変更しません。");
                }
                if t.job.as_ref().is_some_and(|job|job.xcode) {
                    eprintln!("警告: Xcode は隔離外で動作します。ビルドスクリプトは Mac のユーザー権限で実行され、ネットワーク、署名、実機へのインストールが可能です。信頼するプロジェクトと依頼だけ承認してください。");
                }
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
                        start(t, &mut self.child, &mut self.run)?;
                    }
                }
            }
            "running"=>{
                if let Some(status)=self.child.as_mut().unwrap().try_wait()? {
                    t.result=if let Some(run)=self.run.take() {
                        run.result(status.success())
                    } else {
                        fixed_output(self.child.as_mut().unwrap())
                    };
                    self.child=None;
                    t.transition(if status.success() && t.result.get("error").is_none() {"succeeded"}
                        else if status.code().is_none() {"interrupted"} else {"failed"});
                } else if t.since.elapsed()>=Duration::from_secs(t.timeout) {
                    stop(&mut self.child).map_err(io::Error::other)?;
                    self.run=None;
                    t.transition("timed_out");
                }
            }
            _=>unreachable!()
        }
        Ok(())
    }
}
fn start(t: &mut Task, slot: &mut Option<Child>, run: &mut Option<Run>) -> io::Result<()> {
    let cmd = if let Some(job) = &t.job {
        match Run::prepare(job) {
            Ok((work,cmd)) => { *run=Some(work); cmd }
            Err(e) => {
                t.result=json!({"error":e.to_string()});
                t.transition("failed");
                return Ok(());
            }
        }
    } else {
        fixed_command(&t.profile,None)?
    };
    match spawn(cmd) {
        Ok(child)=>{*slot=Some(child);t.transition("running")}
        Err(_)=>{*run=None;t.result=json!({"error":"worker spawn failed"});t.transition("failed")}
    }
    Ok(())
}


pub(crate) fn fixed_output(child:&mut Child)->Value {
    let output=child.stdout.take().unwrap().take(4096);
    serde_json::from_reader(output).unwrap_or(json!({"error":"worker interrupted"}))
}

pub(crate) fn fixed_command(profile:&str,build:Option<&crate::provenance::Build>)->io::Result<Command> {
    // On Linux keep using the exact running Host binary across rebuilds.
    #[cfg(target_os="linux")]
    let mut cmd = Command::new("/proc/self/exe");
    #[cfg(not(target_os="linux"))]
    let mut cmd = Command::new(std::env::current_exe()?);
    if let Some(build)=build {
        cmd.args(["run-verified",profile,&build.commit,&build.sha256]);
    } else {
        cmd.args(["run",profile]);
    }
    cmd.env_clear().current_dir("/")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    Ok(cmd)
}

pub(crate) fn spawn(mut cmd:Command)->io::Result<Child> {
    cmd.process_group(0).stdin(Stdio::null());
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
    cmd.spawn()
}

pub(crate) fn stop(slot:&mut Option<Child>)->Result<(),&'static str> {
    if let Some(child)=slot {
        // Workers have a private process group including their MCP helper.
        if unsafe {libc::getpgid(child.id() as i32)} == child.id() as i32 {
            unsafe {libc::kill(-(child.id() as i32),libc::SIGKILL);}
        }
        child.kill().map_err(|_|"kill failed")?;
        child.wait().map_err(|_|"wait failed")?;
        *slot=None;
    }
    Ok(())
}
impl Drop for Queue {
    fn drop(&mut self){let _=stop(&mut self.child);}
}

pub fn serve(dir:&str, mut policy: Policy)->io::Result<()> {
    // Accept shared configuration files, but only advertise runnable profiles.
    #[cfg(not(target_os="linux"))]
    policy.profiles.remove("hip-benchmark");
    policy.jobs.validate_paths(std::path::Path::new(dir))?;
    let session=crate::ipc::Session::start(std::path::Path::new(dir))?;
    let benchmarks=Some(crate::run_state::Native::open(std::path::Path::new(dir),policy.min_gb_s)?);
    let rx=terminal();
    eprintln!("Host ready at {dir} | auto_approve={:?} max_timeout_sec={}", policy.profiles, policy.timeout);
    if policy.jobs.registry.is_some() || !policy.jobs.roots.is_empty() {eprintln!("Host tasks: {}",policy.jobs.describe());}
    let mut queue=Queue { policy, benchmarks, tasks:Vec::new(), child:None, run:None, storage_error:None };
    loop {
        let decision=match rx.try_recv(){
            Ok(s)=>Some(s),Err(mpsc::TryRecvError::Empty)=>None,Err(_)=>break
        };
        queue.tick(decision)?;
        session.poll(|req|queue.call(&req).unwrap_or_else(|e|json!({"error":e})))?;
        if let Some(e)=queue.storage_error.take(){return Err(e)}
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

pub fn terminal()->mpsc::Receiver<String> {
    let (tx,rx)=mpsc::sync_channel(8);
    thread::spawn(move || {
        let mut stdin=io::stdin().lock();
        while let Ok(Some(line))=protocol::read(&mut stdin) {
            if tx.send(line).is_err(){break}
        }
    });
    rx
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
    fn unidentified_mcp_never_uses_the_allowlist(){
        let mut q=Queue::default();
        q.policy.profiles.insert("cpu-smoke".into());
        let request=json!({"manual_only":true,"name":"host_execute","arguments":{"request_id":"external","profile":"cpu-smoke"}});
        assert_eq!(q.call(&request).unwrap()["approval"],"manual");
        q.tick(None).unwrap();
        assert_eq!(q.tasks[0].state,"awaiting_approval");
        assert!(q.child.is_none());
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
