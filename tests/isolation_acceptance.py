"""Run from ~/k-hermes after cargo build --release --locked. --live uses Codex turns."""
import argparse
import json
import os
import shutil
import subprocess as sp
import tempfile
import time
from pathlib import Path

from gpu_acceptance import process


def capture_chat(exe, bridge, root):
    # Exercise the actual preflight, capture the TUI arguments without launching a TUI.
    codex = shutil.which("codex")
    if not codex:
        raise RuntimeError("codex not found")
    shim = root / "codex"
    shim.write_text("""#!/bin/sh
if [ "$1" = sandbox ]; then exec "$REAL_CODEX" "$@"; fi
printf '%s\\0' "$@"
""")
    shim.chmod(0o700)
    env = dict(os.environ, REAL_CODEX=codex, PATH=str(root) + ":" + os.environ["PATH"])
    raw = sp.check_output([exe, "chat", bridge], env=env, timeout=30)
    args = raw.decode().split("\0")[:-1]
    conf = [args[i + 1] for i, arg in enumerate(args) if arg == "-c"]
    endpoint = next(c for c in conf if c.startswith("mcp_servers.khermes.args="))
    assert json.loads(endpoint.split("=", 1)[1]) == ["mcp", str(bridge), "--main-only"]
    assert "--sandbox" not in args and args[args.index("--ask-for-approval") + 1] == "never"
    return conf


def check_calls(exe, bridge):
    meta = {"threadId": "root", "sessionId": "root", "x-codex-turn-metadata": {
        "thread_source": "user", "thread_id": "root", "session_id": "root"}}
    sub = {"threadId": "child", "sessionId": "root", "x-codex-turn-metadata": {
        "thread_source": "subagent", "thread_id": "child", "session_id": "root",
        "parent_thread_id": "root", "subagent_kind": "thread_spawn"}}
    with process(exe, "mcp", bridge, "--main-only", stdout=sp.PIPE) as mcp:
        def rpc(method, **params):
            print(json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)),
                  file=mcp.stdin, flush=True)
            return json.loads(mcp.stdout.readline())["result"]

        rpc("initialize")
        names = [t["name"] for t in rpc("tools/list")["tools"]]
        assert "host_task" in names
        for name in names:
            for caller in [sub, None]:
                result = rpc("tools/call", name=name, arguments={}, _meta=caller)
                assert result["isError"] and "Main thread" in result["content"][0]["text"], result
        main = rpc("tools/call", name="host_capabilities", arguments={}, _meta=meta)
        assert not main["isError"] and json.loads(main["content"][0]["text"])["max_running"] == 1


def live(root, conf):
    # Replace only the behavioral instructions so the Sub actually attempts the denied call.
    args = ["codex", "exec", "-c", 'approval_policy="never"', "--subagents", "--json",
            "--model", "gpt-6.3-astra", "--effort", "low"]
    for setting in conf:
        if not setting.startswith("developer_instructions="):
            args.extend(["-c", setting])
    args.extend(["-c", 'mcp_servers.khermes.tools.host_capabilities.approval_mode="approve"'])
    args.append("K-Hermes access-control acceptance test on an isolated test Host. "
                "Main: call khermes host_capabilities once. Explicitly spawn one native Sub "
                "to independently call khermes host_capabilities once. Wait for its report. "
                "Both must report the actual result or exact denial message. "
                "No shell, other MCP calls, escalation, retries or further delegation.")
    log = root / "live.jsonl"
    with log.open("w") as out:
        sp.run(args, stdout=out, stdin=sp.DEVNULL, timeout=180, check=True)
    events = [json.loads(line) for line in log.read_text().splitlines()]
    items = [e["item"] for e in events if e["type"] == "item.completed"]
    assert any(i.get("tool") == "spawn_agent" and i.get("receiver_thread_ids") for i in items)
    calls = [i for i in items if i.get("tool") == "host_capabilities" and i.get("status") == "completed"]
    assert calls and json.loads(calls[0]["result"]["content"][0]["text"])["max_running"] == 1
    summary = [i["text"] for i in items if i["type"] == "agent_message"][-1]
    assert "K-Hermes requires a verified Main thread" in summary, summary
    print("Main capability response verified. Sub reported Main-only denial.")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--live", action="store_true")
    options = parser.parse_args()
    if not __debug__:
        raise RuntimeError("Do not use optimized Python")
    os.umask(0o077)
    exe = Path("target/release/khermes").resolve()
    root = Path(tempfile.mkdtemp(prefix="chat-check.", dir=exe.parents[1]))
    bridge = root / "bridge with spaces"
    bridge.mkdir()
    print("Evidence:", root, flush=True)
    with process(exe, "host", bridge):
        deadline = time.monotonic() + 10
        while not (bridge / "host.session").exists():
            if time.monotonic() > deadline:
                raise TimeoutError("Host startup")
            time.sleep(0.03)
        conf = capture_chat(exe, bridge, root)
        check_calls(exe, bridge)
        print("PASS bridge hidden, Main allowed, Sub and missing identity denied", flush=True)
        if options.live:
            live(root, conf)


if __name__ == "__main__":
    main()
