"""Offline regression tests for the development coordinator."""
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch
from types import SimpleNamespace

spec = importlib.util.spec_from_file_location("develop", Path(__file__).resolve().parents[1] / "src/develop.py")
dev = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dev)


class Development(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.run_dir = Path(temp.name).resolve()
        self.tree = self.run_dir / "integration"
        (self.tree / "src").mkdir(parents=True)
        self.source = self.tree / "src/a.rs"
        self.source.write_text("fn a() {}\n")
        dev.git(self.tree, "init", "-q")
        dev.git(self.tree, "add", ".")
        self.commit = self.save()

    def save(self):
        dev.git(self.tree, "-c", "user.name=Test", "-c", "user.email=test@example.org",
                "commit", "--allow-empty", "-qm", "fixture")
        return dev.git(self.tree, "rev-parse", "HEAD")

    def test_limit_and_paths(self):
        for paths in ([], ["src/a.rs"] * 2, ["src/A.rs", "src/a.rs"],
                      ["tests/../src/a.rs"], ["build.rs"], [f"src/{i}.rs" for i in range(9)]):
            with self.assertRaises(ValueError):
                dev.paths(paths)

    def test_ambiguous_patch(self):
        for src in ("abcabc", "other"):
            with self.assertRaises(ValueError):
                dev.apply(src, {"edits": [{"before": "abc", "after": "def"}]})

    def test_eight_parallel_workers(self):
        barrier = threading.Barrier(8, timeout=5)
        args = SimpleNamespace(goal="test", files=[f"src/{i}.rs" for i in range(8)], context=[])

        def answer(run, name, prompt, schema):
            if name == "main":
                return {"assignments": args.files}
            barrier.wait()
            return {"edits": [{"before": "", "after": name}]}

        with patch.object(dev, "ask", answer):
            changes = dev.develop(self.run_dir, self.tree, args)
        self.assertEqual(list(changes.values()), [f"sub-{i+1}" for i in range(8)])

    def test_worker_failure_no_partial_write(self):
        args = SimpleNamespace(goal="test", files=["src/a.rs", "src/b.rs"], context=[])
        replies = [{"assignments": args.files}, {"edits": []}, {"edits": []}]
        with patch.object(dev, "ask", side_effect=replies), self.assertRaises(ValueError):
            dev.develop(self.run_dir, self.tree, args)
        dev.snapshot(self.tree, self.commit)

    def test_failed_test_stops_gpu(self):
        # Keep Git checks real while replacing the test subprocess.
        real = subprocess.run
        calls = []

        def fail(cmd, **kw):
            if cmd[0] == "git":
                return real(cmd, **kw)
            calls.append(cmd)
            raise subprocess.CalledProcessError(1, cmd)

        with patch.object(subprocess, "run", fail), self.assertRaises(subprocess.CalledProcessError):
            dev.verify(self.tree, self.commit, self.run_dir, True)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][-4:], ["cargo", "test", "--locked", "--offline"])

    def test_invalidated_report(self):
        report = self.run_dir / "report.json"
        report.write_text(json.dumps(dict(status="passed", commit=self.commit)))
        dev.check(self.run_dir)
        self.source.write_text("modified")
        with self.assertRaises(ValueError):
            dev.check(self.run_dir)
        self.source.write_text("fn a() {}\n")
        self.save()
        with self.assertRaises(ValueError):
            dev.check(self.run_dir)


if __name__ == "__main__":
    unittest.main()
