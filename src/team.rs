// Planning never registers the K-Hermes MCP server. Only the execution turn
// receives the Host endpoint, after the CLI has reported both worker results.
use serde_json::{json, Value};
use std::{
    collections::BTreeSet, fs, io::{self, BufRead, BufReader}, path::Path,
    process::{Command, Stdio}, thread, time::{Duration, Instant},
};

#[derive(Default)]
struct Activity {
    spawned: BTreeSet<String>,
    done: BTreeSet<String>,
    completions: BTreeSet<String>,
    failed: bool,
}

impl Activity {
    fn observe(&mut self, event: &Value) {
        if event["type"] == "turn.failed" { self.failed = true; }
        if event["type"] != "item.completed" { return; }
        let item = &event["item"];
        match item["type"].as_str() {
            Some("collab_tool_call") => {
                if item["status"] != "completed" { self.failed = true; return; }
                if item["tool"] == "spawn_agent" {
                    if let Some(ids) = item["receiver_thread_ids"].as_array() {
                        for id in ids.iter().filter_map(Value::as_str).filter(|s|!s.is_empty()) {
                            self.spawned.insert(id.to_owned());
                        }
                    }
                }
                if let Some(states) = item["agents_states"].as_object() {
                    for (id, state) in states {
                        match state["status"].as_str() {
                            Some("completed") => { self.done.insert(id.clone()); }
                            Some("errored" | "interrupted" | "not_found") => self.failed = true,
                            _ => (),
                        }
                    }
                }
                eprintln!("team: {} spawned, {} confirmed complete", self.spawned.len(), self.done.len());
            }
            Some("sub_agent_activity") if item["kind"] == "completed" => {
                if let Some(id) = item["id"].as_str() { self.completions.insert(id.into()); }
            }
            Some("mcp_tool_call" | "command_execution" | "file_change") => self.failed = true,
            _ => (),
        }
    }

    fn check(&self) -> io::Result<&'static str> {
        if !self.failed && self.spawned.len() == 2 {
            if self.spawned == self.done { return Ok("thread_ids"); }
            if self.done.is_empty() && self.completions.len() == 2 {
                return Ok("activity_count");
            }
        }
        Err(io::Error::other(format!(
            "team incomplete: spawned={}, completed={}, completion events={}, failed={}; no Host task submitted",
            self.spawned.len(), self.done.len(), self.completions.len(), self.failed
        )))
    }
}

pub fn plan(work: &Path, prompt: &str) -> io::Result<Value> {
    let dir = work.join("planning");
    fs::create_dir(&dir)?;
    let instruction = format!(
        "K-Hermes の計画担当 Main です。ユーザー依頼は末尾のデータです。実行は後段が担当します。\n\
         必ず標準の spawn_agent で別々の Sub をちょうど2個並列に起動してください。\n\
         1人目は依頼に適する試験とその理由を、2人目は結果の合格条件と解釈上の注意を独立に検討します。\n\
         各 Sub には追加の委任、外部ツール、コマンド、実機操作を禁止し、短い回答だけ求めます。\n\
         利用可能な操作は機能照会、CPUの1から100万までの総和、HIPの同一16MiB領域への32回の書き込みと最終値の検証です。\n\
         両方の終了を wait で確認し、2人の提案と統合した試験計画を日本語で簡潔に返してください。\n\
         実測値は作らず、測定は最大1件、照会のみの依頼では測定不要です。依頼文: {prompt}"
    );
    eprintln!("team: starting Main and two native workers");
    let mut child = Command::new("codex")
        .args(["exec","--json","--ephemeral","--ignore-user-config","--skip-git-repo-check",
            "--subagents","--disable","shell_tool","--sandbox","read-only",
            "--model","gpt-6.3-astra","--color","never",
            "-c","model_reasoning_effort=\"low\"",
            "-c","agents.max_concurrent_threads_per_session=2",
            "-c","agents.max_depth=1",
            "-c","agents.default_subagent_model=\"gpt-6.3-astra\""])
        .arg("--output-last-message").arg(dir.join("plan"))
        .arg(instruction).current_dir(&dir).stdin(Stdio::null())
        .stdout(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().unwrap();
    let reader = thread::spawn(move || -> io::Result<Activity> {
        let mut activity = Activity::default();
        for line in BufReader::new(stdout).lines() {
            let event: Value = serde_json::from_str(&line?)?;
            if event["type"] == "error" || event["type"] == "turn.failed" {
                eprintln!("team: {}", event["message"].as_str()
                    .or(event["error"]["message"].as_str()).unwrap_or("Codex turn failed"));
            }
            activity.observe(&event);
        }
        Ok(activity)
    });
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() { return Err(io::Error::other(format!("planning failed: {status}"))); }
            break;
        }
        if start.elapsed() >= Duration::from_secs(240) {
            let _ = child.kill();
            child.wait()?;
            return Err(io::Error::other("planning timed out"));
        }
        thread::sleep(Duration::from_millis(150));
    }
    let activity = reader.join().map_err(|_|io::Error::other("event reader failed"))??;
    let evidence = activity.check()?;
    let plan = fs::read_to_string(dir.join("plan"))?;
    if plan.trim().is_empty() || plan.len() > 16384 {
        return Err(io::Error::other("invalid planning output"));
    }
    eprintln!("team: planning complete ({evidence}); starting execution");
    Ok(json!({"workers":activity.spawned,"completion_evidence":evidence,"plan":plan.trim()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(tool: &str, ids: Value, states: Value) -> Value {
        json!({"type":"item.completed","item":{"type":"collab_tool_call","tool":tool,
            "status":"completed","receiver_thread_ids":ids,"agents_states":states}})
    }
    #[test]
    fn requires_two_distinct_completed_workers() {
        let mut a = Activity::default();
        for id in ["a","a","b"] {
            a.observe(&event("spawn_agent",json!([id]),json!({})));
            assert!(a.check().is_err());
        }
        a.observe(&event("wait",json!([]),json!({"a":{"status":"completed"}})));
        assert!(a.check().is_err());
        a.observe(&event("wait",json!([]),json!({"b":{"status":"completed"}})));
        assert_eq!(a.check().unwrap(),"thread_ids");
        a.observe(&event("spawn_agent",json!(["c"]),json!({})));
        assert!(a.check().is_err());
    }
    #[test]
    fn counts_distinct_completion_events_when_thread_ids_are_absent() {
        let mut a = Activity::default();
        a.observe(&event("spawn_agent",json!(["a","b"]),json!({})));
        for id in ["first","first","second"] {
            a.observe(&json!({"type":"item.completed","item":{
                "type":"sub_agent_activity","kind":"completed","id":id
            }}));
            if id == "first" { assert!(a.check().is_err()); }
        }
        assert_eq!(a.check().unwrap(), "activity_count");
    }

    #[test]
    fn failed_worker_prevents_execution() {
        let mut a = Activity::default();
        a.observe(&event("spawn_agent",json!(["a","b"]),json!({})));
        a.observe(&event("wait",json!([]),json!({"a":{"status":"completed"},"b":{"status":"errored"}})));
        assert!(a.check().is_err());
    }
}
