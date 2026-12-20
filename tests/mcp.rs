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
    assert_eq!(rpc("tools/list",json!({}))["tools"].as_array().unwrap().len(),5);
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
    drop(input);
    drop(terminal);
    assert!(mcp.wait().unwrap().success());
    assert!(host.wait().unwrap().success());
    fs::remove_dir(dir).unwrap();
}
