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
    let request=json!({"version":1,"run_id":"native","request_id":"gpu1","profile":profile,
        "timeout_sec":10,"commit":"a".repeat(40)});
    let mut partial=request.clone();
    partial.as_object_mut().unwrap().remove("commit");
    assert!(tool("host_benchmark",partial)["error"].is_string());
    let gpu=tool("host_benchmark",request.clone());
    assert_eq!(gpu["backend"],"native");
    assert_eq!(gpu["approval"],"manual");
    let task=json!({"task_id":gpu["task_id"]});
    let cpu=tool("host_execute",json!({"request_id":"cpu3","profile":"cpu-smoke"}));
    let cpu_task=json!({"task_id":cpu["task_id"]});
    assert_eq!(tool("host_status",task.clone())["state"],"awaiting_approval");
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
