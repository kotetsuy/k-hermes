use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::DirBuilderExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[test]
fn mock_mcp_serial_approval_retry_and_replay() {
    let dir = std::env::temp_dir().join(format!("kh-mock-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let launch = || {
        let mut host = Command::new(env!("CARGO_BIN_EXE_khermes"))
            .arg("mock-host")
            .arg(&dir)
            .arg("examples/mock-fps.json")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(host.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(line.contains("Mock Host ready"), "{line}");
        host
    };
    let mut host = launch();
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_khermes"))
        .arg("mock-mcp")
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(mcp.stdout.take().unwrap());
    let mut rpc = |method: &str, params: Value| {
        writeln!(
            mcp.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    };
    rpc("initialize", json!({}));
    assert_eq!(
        rpc("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    let mut call = |name: &str, args: Value| {
        let v = rpc("tools/call", json!({"name":name,"arguments":args}));
        serde_json::from_str::<Value>(v["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let submit = |n: u32| json!({"version":1,"request_id":format!("req-{n}"),"run_id":"demo","commit":format!("{n:040x}"),"timeout_sec":10,"profile":"hip-benchmark"});
    let mut bad = submit(1);
    bad["minimum"] = json!(0);
    assert!(call("host_benchmark", bad)["error"].is_string());
    let mut other = submit(3);
    other["run_id"] = json!("other");
    for n in 1..=2 {
        let id = call("host_benchmark", submit(n))["task_id"].clone();
        let task = json!({"task_id":id});
        assert_eq!(
            call("host_status", task.clone())["state"],
            "awaiting_approval"
        );
        if n == 1 {
            let b = call("host_benchmark", other.clone());
            assert_eq!(
                call("host_status", json!({"task_id":b["task_id"]}))["state"],
                "queued"
            );
            assert_eq!(
                call("host_cancel", json!({"task_id":b["task_id"]}))["run_state"],
                "cancelled"
            );
        }
        writeln!(
            host.stdin.as_mut().unwrap(),
            "approve {}",
            id.as_str().unwrap()
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let v = call("host_status", task.clone());
            if v["state"] == "succeeded" {
                assert_eq!(
                    v["run_state"],
                    if n == 1 { "retryable" } else { "accepted" }
                );
                assert_eq!(v["result"]["actual"], if n == 1 { 199.9 } else { 200.0 });
                break;
            }
            assert!(Instant::now() < deadline, "{v}");
        }
        if n == 1 {
            host.kill().unwrap();
            host.wait().unwrap();
            host = launch();
            assert_eq!(call("host_benchmark", submit(1))["task_id"], id);
            let mut conflict = submit(1);
            conflict["commit"] = json!("b".repeat(40));
            assert!(call("host_benchmark", conflict)["error"].is_string());
            let mut changed = submit(2);
            changed["timeout_sec"] = json!(20);
            assert!(call("host_benchmark", changed)["error"].is_string());
        }
    }
    drop(mcp.stdin.take());
    drop(host.stdin.take());
    assert!(mcp.wait().unwrap().success());
    assert!(host.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}
