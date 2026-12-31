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
        dev.git(self.tree, "config", "user.name", "Test")
        dev.git(self.tree, "config", "user.email", "test@example.org")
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
            if name == "draft":
                return dict(message=f"API {run.name}", edits=[dict(before="", after=run.name)])
            self.assertIn("API sub-8", prompt)
            self.assertIn("+sub-1", prompt)
            edits = [dict(before="sub-1", after="revised")] if run.name == "sub-1" else []
            return dict(message="checked", edits=edits)

        with patch.object(dev, "ask", answer):
            heads = dev.develop(self.run_dir, self.tree, args)
        dev.snapshot(self.tree, self.commit)
        self.assertEqual(len(set(heads)), 8)
        for i, head in enumerate(heads):
            tree = self.run_dir / f"sub-{i+1}" / "worktree"
            dev.snapshot(tree, head)
            self.assertEqual(dev.git(tree, "diff", "--name-only", self.commit, head), args.files[i])
        board = dev.Board(self.run_dir)
        self.assertEqual(len(board.read("ready")), 8)
        with self.assertRaises(ValueError):
            dev.integrate(self.tree, self.commit, args.files, heads[::-1])
        result = dev.integrate(self.tree, self.commit, args.files, heads)
        dev.snapshot(self.tree, result)
        self.assertEqual((self.tree / args.files[0]).read_text(), "revised")

    def test_single_worker(self):
        args = SimpleNamespace(goal="test", files=["src/a.rs"], context=[])
        replies = [{"assignments": args.files}, dict(message="ok", edits=[dict(before="a", after="b")])]
        with patch.object(dev, "ask", side_effect=replies) as ask:
            heads = dev.develop(self.run_dir, self.tree, args)
        self.assertEqual(ask.call_count, 2)
        dev.integrate(self.tree, self.commit, args.files, heads)
        self.assertEqual(self.source.read_text(), "fn b() {}\n")

    def test_worker_failure_no_partial_write(self):
        args = SimpleNamespace(goal="test", files=["src/a.rs", "src/b.rs"], context=[])
        replies = [{"assignments": args.files}, dict(message="bad", edits=[]), dict(message="bad", edits=[])]
        with patch.object(dev, "ask", side_effect=replies), self.assertRaises(ValueError):
            dev.develop(self.run_dir, self.tree, args)
        dev.snapshot(self.tree, self.commit)
        self.assertEqual(len(dev.Board(self.run_dir).read("failed")), 2)
        self.assertFalse(dev.Board(self.run_dir).read("ready"))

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
