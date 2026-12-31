// Exercise the actual MCP subprocess and Host with a scripted CLI peer.
// This test requires neither a model login nor GPU access.
use std::{fs, io::{BufRead, BufReader, Write}, os::unix::fs::PermissionsExt,
    process::{Command, Stdio}, time::{Duration, Instant}};
use serde_json::Value;

#[test]
fn scripted_cpu_round_trip() {
    round_trip("agent");
}

#[test]
fn scripted_team_round_trip() {
    round_trip("team");
}

fn round_trip(mode: &str) {
    let root = std::env::temp_dir().join(format!("kh-{mode}-test-{}",std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let peer = root.join("codex");
    fs::write(&peer, r#"#!/bin/sh
set -eu
for arg in "$@"; do
    if [ "${previous:-}" = --output-last-message ]; then answer=$arg; fi
    previous=$arg
done
case " $* " in
    *" --subagents "*)
        case "$*" in *"mcp_servers.khermes"*) exit 1;; esac
        echo 'CPU checksum plan' > "$answer"
        echo '{"type":"item.completed","item":{"type":"collab_tool_call","tool":"spawn_agent","receiver_thread_ids":["A"],"status":"completed"}}'
        echo '{"type":"item.completed","item":{"type":"collab_tool_call","tool":"spawn_agent","receiver_thread_ids":["B"],"status":"completed"}}'
        echo '{"type":"item.completed","item":{"type":"collab_tool_call","tool":"wait","agents_states":{"A":{"status":"completed"},"B":{"status":"completed"}},"status":"completed"}}'
        exit 0 ;;
esac
if [ "$MODE" = team ]; then
    case "$*" in *"CPU checksum plan"*) ;; *) exit 1;; esac
fi
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"host_cpu_smoke","arguments":{},"_meta":{"threadId":"main","sessionId":"main","x-codex-turn-metadata":{"thread_source":"user","thread_id":"main","session_id":"main"}}}}' |
    "$BIN" agent-mcp "$BASE" "$PWD" > response
grep -q succeeded response
echo 'CPU test response' > "$answer"
"#).unwrap();
    fs::set_permissions(&peer,fs::Permissions::from_mode(0o700)).unwrap();
    let bin = env!("CARGO_BIN_EXE_khermes");
    let mut host = Command::new(bin).arg("host").arg(&root)
        .stdin(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut log = BufReader::new(host.stderr.take().unwrap());
    let mut line = String::new();
    log.read_line(&mut line).unwrap();
    assert!(line.contains("Host ready"));
    let agent = Command::new(bin).arg(mode).env("MODE",mode).arg(&root).arg("CPU")
        .env("BIN",bin).env("BASE",&root).env("PATH",format!("{}:/usr/bin:/bin",root.display()))
        .stdout(Stdio::piped()).spawn().unwrap();
    let deadline = Instant::now()+Duration::from_secs(6);
    let (tx,rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in log.lines().map_while(Result::ok) {
            if line.contains("Within 60s") {
                tx.send(line.split_whitespace().nth(4).unwrap().to_owned()).unwrap();
            }
        }
    });
    let id = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
    writeln!(host.stdin.as_mut().unwrap(),"approve {id}").unwrap();
    let out = agent.wait_with_output().unwrap();
    drop(host.stdin.take());
    host.wait().unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(out.status.success());
    let result:Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["host"]["task"]["task_id"],id);
    assert_eq!(result["host"]["task"]["result"]["sum"],500000500000u64);
    if mode == "team" {
        assert_eq!(result["team"]["workers"],serde_json::json!(["A","B"]));
        assert_eq!(result["team"]["plan"],"CPU checksum plan");
    } else {
        assert!(result.get("team").is_none());
    }
    assert_eq!(result["agent_report"],"CPU test response");
}
