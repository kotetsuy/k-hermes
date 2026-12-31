use serde_json::{json,Value};
use std::{fs,io::{BufReader,BufRead,Write},os::unix::fs::DirBuilderExt,
    process::{Command,Stdio},time::{Duration,Instant},thread::sleep};

const BIN:&str=env!("CARGO_BIN_EXE_khermes");

#[test]
fn host_mcp_roundtrip(){
    let dir=std::env::temp_dir().join(format!("kh-test-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let path=dir.join("host.session");
    let mut host=Command::new(BIN).arg("host").arg(&dir).stdin(Stdio::piped()).spawn().unwrap();
    let mut terminal=host.stdin.take().unwrap();
    let deadline=Instant::now()+Duration::from_secs(5);
    while !path.exists(){assert!(Instant::now()<deadline);sleep(Duration::from_millis(10))}
    assert!(!Command::new(BIN).arg("host").arg(&dir).status().unwrap().success());
    let mut mcp=Command::new(BIN).arg("mcp").arg(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input=mcp.stdin.take().unwrap();
    let mut output=BufReader::new(mcp.stdout.take().unwrap());
    let mut id=0;
    let mut rpc=|method:&str,params:Value|{
        id+=1;
        writeln!(input,"{}",json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).unwrap();
        let mut s=String::new();
        output.read_line(&mut s).unwrap();
        let msg:Value=serde_json::from_str(&s).unwrap();
        assert_eq!(msg["id"],id);
        msg["result"].clone()
    };
    assert_eq!(rpc("initialize",json!({}))["serverInfo"]["name"],"khermes");
    assert_eq!(rpc("tools/list",json!({}))["tools"].as_array().unwrap().len(),9);
    let mut tool=|name:&str,args:Value|{
        let v=rpc("tools/call",json!({"name":name,"arguments":args}));
        serde_json::from_str::<Value>(v["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(tool("host_capabilities",json!({}))["max_running"],1);
    let args=json!({"request_id":"cpu1","profile":"cpu-smoke"});
    let mut bad=args.clone();
    bad["command"]=json!("untrusted");
    assert!(tool("host_execute",bad)["error"].is_string());
    let a=tool("host_execute",args.clone())["task_id"].clone();
    assert_eq!(tool("host_execute",args)["task_id"],a);
    assert!(tool("host_benchmark",json!({"request_id":"cpu1","profile":"hip-benchmark"}))["error"].is_string());
    let b=tool("host_execute",json!({"request_id":"cpu2","profile":"cpu-smoke"}))["task_id"].clone();
    assert_eq!(tool("host_status",json!({"task_id":a}))["state"],"awaiting_approval");
    assert_eq!(tool("host_status",json!({"task_id":b}))["state"],"queued");
    writeln!(terminal,"approve {}",a.as_str().unwrap()).unwrap();
    loop {
        let v=tool("host_status",json!({"task_id":a}));
        if v["state"]=="succeeded" {assert_eq!(v["result"]["sum"],500000500000u64);break}
        assert!(Instant::now()<deadline);
        sleep(Duration::from_millis(15));
    }
    assert_eq!(tool("host_status",json!({"task_id":b}))["state"],"awaiting_approval");
    writeln!(terminal,"deny {}",b.as_str().unwrap()).unwrap();
    loop {
        if tool("host_status",json!({"task_id":b}))["state"]=="cancelled"{break}
        assert!(Instant::now()<deadline);
        sleep(Duration::from_millis(15));
    }
    // A persistent benchmark and ordinary jobs share a single approval/execution slot.
    let profile=if cfg!(target_os="macos") {"metal-copy"} else {"hip-benchmark"};
    let build=tool("host_capabilities",json!({}))["benchmark"]["build"].clone();
    let commit=env!("KH_BUILD_COMMIT");
    let request=json!({"version":1,"run_id":"native","request_id":"gpu1","profile":profile,
        "timeout_sec":10,"commit":if commit.is_empty() {"a".repeat(40)}else{commit.to_owned()}});
    let mut partial=request.clone();
    partial.as_object_mut().unwrap().remove("commit");
    assert!(tool("host_benchmark",partial)["error"].is_string());
    let gpu=tool("host_benchmark",request.clone());
    if commit.is_empty() {
        assert!(build.is_null());
        assert_eq!(gpu["error"],"unverified_build");
        drop(input);
        drop(terminal);
        assert!(mcp.wait().unwrap().success());
        assert!(host.wait().unwrap().success());
        fs::remove_dir(dir).unwrap();
        return
    }
    assert_eq!(build["commit"],commit);
    assert_eq!(build["sha256"].as_str().unwrap().len(),64);
    let mut wrong=request.clone();
    wrong["request_id"]=json!("wrong");
    wrong["commit"]=json!("0".repeat(40));
    assert_eq!(tool("host_benchmark",wrong)["error"],"commit_mismatch");
    assert_eq!(gpu["backend"],"native");
    assert_eq!(gpu["approval"],"manual");
    let task=json!({"task_id":gpu["task_id"]});
    let cpu=tool("host_execute",json!({"request_id":"cpu3","profile":"cpu-smoke"}));
    let cpu_task=json!({"task_id":cpu["task_id"]});
    let pending=tool("host_status",task.clone());
    assert_eq!(pending["state"],"awaiting_approval");
    assert_eq!(pending["build"],build);
    assert_eq!(pending["commit_verified"],false);
    assert_eq!(tool("host_status",cpu_task.clone())["state"],"queued");
    assert_eq!(tool("host_cancel",task)["run_state"],"cancelled");
    let mut next=request.clone();
    next["run_id"]=json!("next");
    next["request_id"]=json!("gpu2");
    let queued=tool("host_benchmark",next.clone());
    assert_eq!(tool("host_status",cpu_task.clone())["state"],"awaiting_approval");
    assert_eq!(tool("host_result",json!({"task_id":queued["task_id"]}))["state"],"queued");
    tool("host_cancel",cpu_task);
    drop(terminal);
    assert!(host.wait().unwrap().success());
    let mut restarted=Command::new(BIN).arg("host").arg(&dir).stdin(Stdio::piped()).spawn().unwrap();
    while !path.exists(){assert!(Instant::now()<deadline);sleep(Duration::from_millis(10))}
    let replay=tool("host_benchmark",next);
    assert_eq!(replay["task_id"],queued["task_id"]);
    assert_eq!(replay["state"],"interrupted");
    assert_eq!(replay["run_state"],"blocked");
    assert_eq!(tool("host_benchmark",request)["run_state"],"cancelled");
    assert_eq!(tool("host_capabilities",json!({}))["benchmark"]["stats"]["attempts"],2);
    drop(input);
    drop(restarted.stdin.take());
    assert!(mcp.wait().unwrap().success());
    assert!(restarted.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn worker_checks_its_own_executable_before_running() {
    let commit=env!("KH_BUILD_COMMIT");
    let info=Command::new(BIN).arg("build-info").output().unwrap();
    let run=|sha:&str,hash:&str| {
        let out=Command::new(BIN).args(["run-verified","cpu-smoke",sha,hash]).output().unwrap();
        let v:Value=serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.success(),v.get("error").is_none());
        v
    };
    if commit.is_empty() {
        assert!(!info.status.success());
        assert_eq!(run(&"0".repeat(40),&"0".repeat(64))["error"],"unverified_build");
        return
    }
    let build:Value=serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(build["commit"],commit);
    let hash=build["sha256"].as_str().unwrap();
    assert_eq!(run(commit,&"0".repeat(64))["error"],"binary_mismatch");
    assert_eq!(run(&"0".repeat(40),hash)["error"],"binary_mismatch");
    let ok=run(commit,hash);
    assert_eq!(ok["sum"],500000500000u64);
    assert_eq!(ok["build"],build);
}
