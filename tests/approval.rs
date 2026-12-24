use serde_json::{json, Value};
use std::{
    fs, io::{BufRead, BufReader}, os::unix::fs::DirBuilderExt,
    process::{Command, Stdio}, time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_khermes");

#[test]
fn cpu_auto_hip_manual() {
    exercise(&["--auto-approve","cpu-smoke"], false);
}

#[test]
fn toml_auto_both() {
    exercise(&["--config","khermes.example.toml"], true);
}

fn exercise(options: &[&str], allow_gpu: bool) {
    let base = std::env::temp_dir().join(format!("kh-policy-{}-{allow_gpu}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&base).unwrap();
    let mut host = Command::new(BIN).arg("host").arg(&base).args(options)
        .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut log = BufReader::new(host.stderr.take().unwrap());
    let mut line = String::new();
    log.read_line(&mut line).unwrap();
    assert!(line.contains("Host ready"),"{line}");
    let call = |name: &str, args: Value| {
        let out = Command::new(BIN).arg("call").arg(&base).arg(name)
            .arg(args.to_string()).output().unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let caps = call("host_capabilities",json!({}));
    assert_eq!(caps["auto_approve"].as_array().unwrap().len(), if allow_gpu && cfg!(target_os="linux") {2} else {1});
    assert!(call("host_execute",json!({"request_id":"bad","profile":"cpu-smoke",
        "auto_approve":true}))["error"].is_string());
    let cpu = json!({"request_id":"cpu1","profile":"cpu-smoke"});
    let task = call("host_execute",cpu.clone());
    assert_eq!(task["approval"],"allowlist");
    let deadline = Instant::now()+Duration::from_secs(5);
    loop {
        let status = call("host_status",json!({"task_id":task["task_id"]}));
        if status["state"] == "succeeded" {
            assert_eq!(status["result"]["sum"],500000500000u64);
            break;
        }
        assert!(Instant::now()<deadline,"{status}");
    }
    assert_eq!(call("host_execute",cpu)["task_id"],task["task_id"]);
    // Never run a hardware benchmark from cargo test.
    if !cfg!(target_os="linux") {
        assert_eq!(caps["profiles"],if caps["metal"]=="unavailable" {
            json!(["cpu-smoke"])
        } else {json!(["cpu-smoke","metal-copy"])});
        assert_eq!(caps["hip"],"unavailable");
        let metal=call("host_benchmark",json!({"request_id":"metal","profile":"metal-copy"}));
        assert_eq!(metal["approval"],"manual");
        assert_eq!(call("host_cancel",json!({"task_id":metal["task_id"]}))["state"],"cancelled");
        let gpu = call("host_benchmark",json!({"request_id":"gpu1","profile":"hip-benchmark"}));
        assert_eq!(gpu["error"],"HIP requires Linux with ROCm");
    } else if !allow_gpu {
        let gpu = call("host_benchmark",json!({"request_id":"gpu1","profile":"hip-benchmark"}));
        let args = json!({"task_id":gpu["task_id"]});
        assert_eq!(gpu["approval"],"manual");
        assert_eq!(call("host_status",args.clone())["state"],"awaiting_approval");
        assert_eq!(call("host_cancel",args)["state"],"cancelled");
    }
    drop(host.stdin.take());
    assert!(host.wait().unwrap().success());
    fs::remove_dir(&base).unwrap();
}
