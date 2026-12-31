"""Run from the checkout after cargo build --release --locked. Requires a GPU and terminal."""
import argparse
import hashlib
import json
import platform
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


@contextmanager
def process(*args, stdout=None):
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=stdout, text=True) as child:
        try:
            yield child
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                raise


def main():
    if not __debug__:
        raise RuntimeError("Run without Python optimization to enable assertions")
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", type=Path, default=Path("target"))
    parser.add_argument("--commit")
    args = parser.parse_args()
    exe = (args.target / "release/khermes").resolve()
    root = Path(tempfile.mkdtemp(prefix="gpu-acceptance.", dir=exe.parents[1]))
    print("Evidence:", root, flush=True)
    sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    def check_head():
        assert not args.commit or args.commit == sha, "unexpected integration commit"
        assert subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip() == sha
        subprocess.run(["git", "diff", "--quiet", "HEAD"], check=True)

    check_head()
    build = dict(commit=sha, sha256=hashlib.sha256(exe.read_bytes()).hexdigest())
    assert json.loads(subprocess.check_output([exe, "build-info"])) == build, build
    profile = "metal-copy" if platform.system() == "Darwin" else "hip-benchmark"
    request = dict(version=1, run_id="gpu", request_id="gpu-1", commit=sha,
                   profile=profile, timeout_sec=30)

    def session(replay=None):
        with process(exe, "host", root) as host, process(
            exe, "mcp", root, stdout=subprocess.PIPE
        ) as mcp:
            deadline = time.monotonic() + 10
            while not (root / "host.session").exists():
                if host.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("Host failed to start")
                time.sleep(0.03)

            def rpc(method, **params):
                msg = dict(jsonrpc="2.0", id=1, method=method, params=params)
                print(json.dumps(msg), file=mcp.stdin, flush=True)
                return json.loads(mcp.stdout.readline())["result"]

            def call(name, **args):
                response = rpc("tools/call", name=name, arguments=args)
                return json.loads(response["content"][0]["text"])

            rpc("initialize")
            caps = call("host_capabilities")
            assert caps["benchmark"]["build"] == build and profile in caps["profiles"], caps
            if replay is not None:
                assert call("host_benchmark", **request) == replay
                assert caps["benchmark"]["stats"]["attempts"] == 1
                return
            wrong = dict(request, commit="0" * len(sha))
            assert call("host_benchmark", **wrong)["error"] == "commit_mismatch"
            print("Wrong commit rejected. Expected build:", build, flush=True)
            check_head()
            task = call("host_benchmark", **request)["task_id"]
            pending = call("host_status", task_id=task)
            assert pending["build"] == build and pending["state"] == "awaiting_approval", pending
            decision = input("Host decision: ")
            check_head()
            print(decision, file=host.stdin, flush=True)
            deadline = time.monotonic() + 65
            while True:
                result = call("host_result", task_id=task)
                if result["run_state"] != "pending":
                    break
                if time.monotonic() >= deadline:
                    raise TimeoutError(task)
                time.sleep(0.1)
            (root / "result.json").write_text(json.dumps(result, indent=2))
            assert result["run_state"] == "accepted" and result["commit_verified"], result
            check_head()
            assert result["latest_task_id"] == task and result["latest_commit"] == sha
            approval = result["history"][0]["approval"]
            assert approval["decision"] == "approved" and approval["build"] == build
            evidence = json.loads((root / result["artifact"]).read_text())
            assert evidence["commit"] == sha and evidence["task_id"] == task
            assert evidence["conditions"]["build"] == build and evidence["correct"]
            assert evidence["metrics"][caps["benchmark"]["profile"]["metric"]] == result["result"]["actual"] > 0
            return result

    result = session()
    session(result)
    print("PASS", profile, result["result"]["actual"], "GB/s, verified build and restart replay")


if __name__ == "__main__":
    main()
