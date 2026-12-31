use serde_json::{json,Value};
use std::{
    fs,io::{BufRead,BufReader,Write},os::unix::fs::{DirBuilderExt,PermissionsExt},
    path::PathBuf,process::{Child,Command,Stdio},thread,time::{Instant,Duration},
};
const BIN:&str=env!("CARGO_BIN_EXE_khermes");

struct Host {dir:PathBuf, child:Child}

impl Host {
    fn new(label:&str)->Self {
        let dir=std::env::temp_dir().join(format!("kh-jobs-{label}-{}",std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        for child in ["ipc","demo"] {
            fs::DirBuilder::new().mode(0o700).create(dir.join(child)).unwrap();
        }
        let peer=dir.join("codex");
        // A scripted model peer tests process lifecycle and report handoff only.
        fs::write(&peer,r#"#!/bin/sh
set -eu
case "$*" in
    *"please wait"*) exec sleep 10;;
    *"follow up"*) case "$*" in *"first answer"*) echo continued > answer;; *) exit 2;; esac;;
    *"failed command"*) echo '{"exit_code":1}' > last; echo failure > answer; exit 0;;
    *) echo 'first answer' > answer;;
esac
echo '{"exit_code":0}' > last
"#).unwrap();
        fs::set_permissions(peer,fs::Permissions::from_mode(0o700)).unwrap();
        let config=dir.join("config.toml");
        fs::write(&config,format!(r#"
[approval]
mode = "allowlist"
auto_approve = ["cpu-smoke"]
[workspace]
roots = ["{}"]
[permissions]
workspace_read = "allow"
workspace_write = "ask"
gpu = "deny"
"#,dir.join("demo").display())).unwrap();
        let mut child=Command::new(BIN).arg("host").arg(dir.join("ipc"))
            .arg("--config").arg(config)
            .env("PATH",format!("{}:/usr/bin:/bin",dir.display()))
            .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut reader=BufReader::new(child.stderr.take().unwrap());
        let mut line=String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("Host ready"),"{line}");
        thread::spawn(move || { for _ in reader.lines() {} });
        Self {dir,child}
    }

    fn call(&self,name:&str,args:Value)->Value {
        let out=Command::new(BIN).arg("call").arg(self.dir.join("ipc")).arg(name)
            .arg(args.to_string()).output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn wait(&self,task:&Value,state:&str)->Value {
        let start=Instant::now();
        loop {
            let t=self.call("host_result",json!({"task_id":task["task_id"]}));
            if t["state"]==state {return t}
            assert!(start.elapsed()<Duration::from_secs(4),"{t}");
            thread::sleep(Duration::from_millis(25));
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _=self.child.wait();
        let _=fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn natural_task_and_followup() {
    let h=Host::new("follow");
    let args=json!({"request_id":"a","workspace":"demo","task":"inspect"});
    let task=h.call("host_task",args.clone());
    let first=h.wait(&task,"succeeded");
    assert_eq!(first["result"]["report"],"first answer");
    assert_eq!(h.call("host_task",args)["task_id"],task["task_id"]);
    let mut next=json!({"request_id":"b","task_id":task["task_id"],"task":"follow up"});
    next["capabilities"]=json!(["workspace_write"]);
    assert!(h.call("host_continue",next.clone())["error"].is_string());
    next.as_object_mut().unwrap().remove("capabilities");
    let follow=h.call("host_continue",next);
    assert_eq!(h.wait(&follow,"succeeded")["result"]["report"],"continued");
    let failed=h.call("host_task",json!({"request_id":"c","workspace":"demo","task":"failed command"}));
    h.wait(&failed,"failed");
}

#[test]
fn scope_and_approval() {
    let mut h=Host::new("approval");
    for args in [
        json!({"request_id":"x","workspace":"../demo","task":"test"}),
        json!({"request_id":"x","workspace":"demo","task":"test","capabilities":["gpu"]}),
        json!({"request_id":"x","workspace":"demo","task":"test","capabilities":["network"]}),
        json!({"request_id":"x","workspace":"demo","task":"test","approval":"allowlist"}),
        json!({"request_id":"x","workspace":"demo","task":"  "}),
    ] {assert!(h.call("host_task",args)["error"].is_string());}
    let t=h.call("host_task",json!({"request_id":"write","workspace":"demo","task":"generate","capabilities":["workspace_write"]}));
    let pending=h.wait(&t,"awaiting_approval");
    assert_eq!(pending["approval"],"manual");
    writeln!(h.child.stdin.as_mut().unwrap(),"approve {}",t["task_id"].as_str().unwrap()).unwrap();
    h.wait(&t,"succeeded");
}

#[test]
fn running_codex_cancels_and_releases_queue() {
    let h=Host::new("cancel");
    let t=h.call("host_task",json!({"request_id":"test","workspace":"demo","task":"please wait"}));
    h.wait(&t,"running");
    let b=h.call("host_execute",json!({"request_id":"cpu","profile":"cpu-smoke"}));
    assert_eq!(b["state"],"queued");
    assert_eq!(h.call("host_cancel",json!({"task_id":t["task_id"]}))["state"],"cancelled");
    h.wait(&b,"succeeded");
}

#[test]
fn natural_tasks_are_disabled_without_workspace_config() {
    let dir=std::env::temp_dir().join(format!("kh-disabled-{}",std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let mut child=Command::new(BIN).arg("host").arg(&dir)
        .args(["--auto-approve","cpu-smoke,hip-benchmark"])
        .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut reader=BufReader::new(child.stderr.take().unwrap());
    let mut line=String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("Host ready"));
    let reply=Command::new(BIN).arg("call").arg(&dir).arg("host_task")
        .arg(json!({"request_id":"x","workspace":"demo","task":"test"}).to_string())
        .output().unwrap();
    assert!(!reply.status.success());
    assert!(String::from_utf8_lossy(&reply.stdout).contains("workspace not enabled"));
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    fs::remove_dir(dir).unwrap();
}

#[test]
fn timeout_releases_workspace() {
    let h=Host::new("timeout");
    let t=h.call("host_task",json!({"request_id":"test","workspace":"demo","task":"please wait","timeout_sec":1}));
    h.wait(&t,"timed_out");
    let next=h.call("host_task",json!({"request_id":"after","workspace":"demo","task":"inspect"}));
    h.wait(&next,"succeeded");
}

#[test]
fn chat_starts_codex_with_expected_endpoint() {
    let h=Host::new("chat");
    let peer=h.dir.join("codex");
    fs::write(&peer, "#!/bin/sh\nexit 0\n").unwrap();
    let denied=Command::new(BIN).arg("chat").arg(h.dir.join("ipc"))
        .env("PATH",&h.dir).output().unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("isolation check failed"));
    fs::write(peer, "#!/bin/sh\nif [ \"$1\" = sandbox ]; then echo bridge-hidden; exit 0; fi\nprintf '%s\\n' \"$@\"\n").unwrap();
    let out=Command::new(BIN).arg("chat").arg(h.dir.join("ipc"))
        .env("PATH",&h.dir).output().unwrap();
    assert!(out.status.success());
    let args=String::from_utf8(out.stdout).unwrap();
    assert!(!args.contains("--sandbox"));
    assert!(args.contains("extends=\":read-only\""));
    assert!(args.contains("=\"deny\""));
    assert!(args.contains("--main-only"));
    assert!(args.contains("mcp_servers.khermes.command="));
    assert!(args.contains(&h.dir.join("ipc").display().to_string()));
    assert!(args.contains("host_continue"));
}

#[test]
fn workspace_mcp_rejects_duplicate_before_shell_start() {
    let dir=std::env::temp_dir().join(format!("kh-path-{}",std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let root=dir.join("demo");
    fs::create_dir(&root).unwrap();
    fs::write(dir.join("scope"),json!({"root":root,"write":true,"gpu":false}).to_string()).unwrap();
    let mut mcp=Command::new(BIN).arg("workspace-mcp").arg(&dir)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input=mcp.stdin.take().unwrap();
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
    writeln!(input,"{}",json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"run","arguments":{"command":"mkdir -p demo && cd demo && touch primes.cpp"}
    }})).unwrap();
    drop(input);
    let out=mcp.wait_with_output().unwrap();
    let reply:Value=serde_json::from_slice(out.stdout.split(|b| *b==b'\n').nth(1).unwrap()).unwrap();
    assert_eq!(reply["result"]["isError"],true);
    assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("already the working directory"));
    assert!(!root.join("demo").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn global_chat_keeps_each_launch_directory() {
    let home=std::env::temp_dir().join(format!("kh-global-{}",std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let home=home.canonicalize().unwrap();
    let config=home.join(".config/khermes");
    fs::create_dir_all(&config).unwrap();
    let first=home.join("projects/first/demo");
    let second=home.join("projects/second project/demo");
    for root in [&first,&second] {fs::create_dir_all(root).unwrap();}
    fs::write(config.join("khermes.toml"),include_str!("../khermes.current.toml")
        .replace("allowed_roots = []","allowed_roots = [\"~/projects\"]")).unwrap();
    let peer=home.join("codex");
    fs::write(&peer,r#"#!/bin/sh
if [ "$1" = sandbox ]; then echo bridge-hidden; exit 0; fi
for arg in "$@"; do
  case "$arg" in
    mcp_servers.khermes.args=*) echo "${arg#*=}"; exit 0;;
  esac
done
exit 1
"#).unwrap();
    fs::set_permissions(peer,fs::Permissions::from_mode(0o700)).unwrap();
    let mut child=Command::new(BIN).arg("host").env("HOME",&home).current_dir(&home)
        .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut reader=BufReader::new(child.stderr.take().unwrap());
    let mut line=String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("Host ready"),"{line}");
    let host=Host {dir:home.clone(),child};
    let launch=|cwd:&PathBuf| {
        let out=Command::new(BIN).env("HOME",&home).env("PATH",&home)
            .current_dir(cwd).output().unwrap();
        assert!(out.status.success(),"{:?}",out.stderr);
        serde_json::from_slice::<Vec<String>>(&out.stdout).unwrap()
    };
    let a=launch(&first);
    let b=launch(&second);
    assert_ne!(a,b);
    assert_eq!(launch(&first),a);
    for (args,root) in [(a,first),(b,second)] {
        let mut mcp=Command::new(BIN).args(args).current_dir(&home)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut input=mcp.stdin.take().unwrap();
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap();
        for (id,tool,params) in [
            (2,"host_capabilities",json!({})),
            (3,"host_task",json!({"task":"test","request_id":"x","workspace":"other"})),
        ] {
            writeln!(input,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":tool,"arguments":params,"_meta":{"threadId":"main","sessionId":"main",
                    "x-codex-turn-metadata":{"thread_source":"user","thread_id":"main","session_id":"main"}}}})).unwrap();
        }
        drop(input);
        let out=mcp.wait_with_output().unwrap();
        let rows:Vec<Value>=String::from_utf8(out.stdout).unwrap().lines()
            .map(|s|serde_json::from_str(s).unwrap()).collect();
        let caps:Value=serde_json::from_str(rows[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(caps["host_tasks"]["directory"],json!(root));
        assert_eq!(rows[2]["result"]["isError"],true);
        assert_eq!(fs::read_dir(root).unwrap().count(),0);
    }
    drop(host);
}
