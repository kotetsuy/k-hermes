// The Codex parent runs the stdio MCP server. Its sandboxed shells must not
// have access to the Host bridge, even to read the session ID and evidence.
use serde_json::Value;
use std::{
    fs, io,
    path::Path,
    process::{Command, Stdio},
};

pub fn profile(dir: &Path) -> io::Result<Vec<String>> {
    let path = dir
        .to_str()
        .ok_or_else(|| io::Error::other("invalid bridge path"))?;
    if path.chars().any(|c| c.is_control() || "*?[]{}".contains(c)) {
        return Err(io::Error::other(
            "bridge path must be a literal path without glob characters",
        ));
    }
    let quoted = serde_json::to_string(path)?;
    Ok(vec![
        "-c".into(),
        format!("permissions.khermes={{extends=\":read-only\",filesystem={{{quoted}=\"deny\"}}}}"),
        "-c".into(),
        "default_permissions=\"khermes\"".into(),
    ])
}

// A failed sandbox launch is not evidence of denial. Require an explicit
// response from the helper and check the same live marker before and after.
pub fn preflight(dir: &Path, profile: &[String]) -> io::Result<()> {
    let marker = dir.join("host.session");
    let before = crate::ipc::load(&marker)?;
    let out = Command::new("codex")
        .arg("sandbox")
        .args(profile)
        .arg("--")
        .arg(std::env::current_exe()?)
        .arg("check-hidden-bridge")
        .arg(dir)
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success()
        || out.stdout != b"bridge-hidden\n"
        || before != crate::ipc::load(&marker)?
    {
        return Err(io::Error::other("Host bridge isolation check failed; check Codex permission profile support, legacy sandbox_mode settings and Host availability"));
    }
    Ok(())
}

pub fn check_hidden(dir: &Path) -> io::Result<()> {
    let denied = |e: &io::Error| {
        matches!(
            e.kind(),
            io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
        )
    };
    // Linux may present an empty mount instead of returning EACCES.
    let hidden = match fs::read_dir(dir) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) => denied(&e),
    };
    if hidden && fs::File::open(dir.join("host.session")).is_err_and(|e| denied(&e)) {
        println!("bridge-hidden");
        return Ok(());
    }
    Err(io::Error::other("Host bridge is readable"))
}

// Only the Codex-provided envelope is considered, never tool arguments.
// This is a policy on a trusted stdio transport, not local-user authentication.
pub fn require_main(params: &Value) -> io::Result<()> {
    let meta = &params["_meta"];
    let turn = &meta["x-codex-turn-metadata"];
    let thread = &turn["thread_id"];
    let ok = turn["thread_source"] == "user"
        && thread.as_str().is_some_and(|s| !s.trim().is_empty())
        && *thread == turn["session_id"]
        && *thread == meta["threadId"]
        && *thread == meta["sessionId"]
        && ["parent_thread_id", "forked_from_thread_id", "subagent_kind"]
            .iter()
            .all(|k| turn[*k].is_null());
    if !ok {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "K-Hermes requires a verified Main thread",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn requires_consistent_root_metadata() {
        let good = json!({"_meta":{"threadId":"root","sessionId":"root",
            "x-codex-turn-metadata":{"thread_source":"user","thread_id":"root","session_id":"root"}}});
        require_main(&good).unwrap();
        for field in [
            "thread_source",
            "session_id",
            "thread_id",
            "parent_thread_id",
            "forked_from_thread_id",
            "subagent_kind",
        ] {
            let mut bad = good.clone();
            bad["_meta"]["x-codex-turn-metadata"][field] = json!("subagent");
            assert!(require_main(&bad).is_err());
        }
        for field in ["threadId", "sessionId", "x-codex-turn-metadata"] {
            let mut bad = good.clone();
            bad["_meta"][field] = Value::Null;
            assert!(require_main(&bad).is_err());
        }
        assert!(require_main(&json!({"arguments":good})).is_err());
    }
}
