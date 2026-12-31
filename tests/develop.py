"""Offline regression tests for the development coordinator."""
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import sys
import os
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

    def rust_project(self):
        for name in ("Cargo.toml", "Cargo.lock"):
            (self.tree / name).touch()
        dev.git(self.tree, "add", ".")
        self.commit = self.save()

    def test_automatic_solo_and_parallel(self):
        self.rust_project()
        for count in (1, 2, 8):
            with self.subTest(count=count):
                run = self.run_dir / str(count)
                run.mkdir()
                args = SimpleNamespace(goal="improve", files=[], context=[])
                files = ["src/a.rs"] + [f"src/t{i}.rs" for i in range(1, count)]

                def answer(folder, name, prompt, schema):
                    if name == "main":
                        self.assertIn('"src/a.rs": ["a"]', prompt)
                        return dict(tasks=[dict(path=p, assignment="edit") for p in files],
                                    context=[], reason="split")
                    if name == "review":
                        self.assertGreater(count, 1)
                        return dict(edits=[], message="ok")
                    before = "fn a() {}" if folder.name in ("main-edit", "sub-1") else ""
                    return dict(edits=[dict(before=before, after="fn b() {}")], message="draft")

                with patch.object(dev, "ask", answer):
                    heads = dev.develop(run, self.tree, args)
                self.assertEqual(len(heads), count)
                self.assertEqual(args.files, files)
                plan = dev.Board(run).read("plan")[0]["data"]
                self.assertEqual(plan["sub_count"], 0 if count == 1 else count)
                self.assertEqual(len(list(run.glob("sub-*"))), plan["sub_count"])
                dev.snapshot(self.tree, self.commit)

    def test_reject_invalid_auto_plan_before_workers(self):
        self.rust_project()
        for paths in ([], ["../outside.rs"], ["src/a.rs"] * 2,
                      [f"src/{i}.rs" for i in range(9)]):
            plan = dict(tasks=[dict(path=p, assignment="edit") for p in paths],
                        context=[], reason="invalid")
            with patch.object(dev, "ask", return_value=plan), self.assertRaises(ValueError):
                dev.auto_plan(self.run_dir, self.tree, SimpleNamespace(goal="test", files=[], context=[]))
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

    def run_development(self, *options, verify=None):
        def answer(folder, stage, prompt, schema):
            if stage == "main":
                return dict(assignments=["implementation", "test"])
            if stage == "review":
                return dict(message="review", edits=[])
            old = "fn a() {}" if folder.name == "sub-1" else ""
            return dict(message="draft", edits=[dict(before=old, after="fn b() {}")])

        cwd = Path.cwd()
        try:
            os.chdir(self.tree)
            with patch.object(sys, "argv", ["develop", "task", "src/a.rs", "src/b.rs", *options]), \
                    patch.object(dev, "ask", answer), patch.object(dev, "verify", side_effect=verify):
                dev.main()
        finally:
            os.chdir(cwd)
        run, = (self.tree / "target").glob("develop-*")
        return run, json.loads((run / "report.json").read_text())

    def test_cleanup_preserves_commits_and_unrelated_worktrees(self):
        other = self.run_dir / "unrelated"
        dev.git(self.tree, "worktree", "add", "--detach", str(other), self.commit)
        run, report = self.run_development()
        self.assertEqual(report["cleanup"]["removed"], ["sub-1", "sub-2", "integration"])
        self.assertEqual(dev.git(self.tree, "worktree", "list", "--porcelain").count("worktree "), 2)
        self.assertTrue(other.is_dir())
        self.assertEqual(dev.git(self.tree, "rev-parse", "HEAD"), self.commit)
        self.assertEqual(dev.git(self.tree, "show", report["ref"] + ":src/b.rs"), "fn b() {}")
        self.assertEqual(dev.git(self.tree, "rev-parse", dev.archive_ref(run) + "/sub-1"),
                         report["workers"][0])
        dev.check(run)
        dev.git(self.tree, "update-ref", report["ref"], self.commit)
        with self.assertRaises(ValueError):
            dev.check(run)

    def test_cleanup_protects_local_files_locks_and_changed_head(self):
        def modify(tree, commit, run, gpu):
            first = run / "sub-1/worktree"
            dev.git(first, "worktree", "lock", str(first))
            dev.git(run / "sub-2/worktree", "checkout", "--detach", "-q", self.commit)
            (tree / "target").mkdir()
            (tree / "target/notes").write_text("keep")
            exclude = self.tree / ".git/info/exclude"
            with exclude.open("a") as f:
                f.write("\n/target/\n")
        run, report = self.run_development(verify=modify)
        self.assertEqual(set(report["cleanup"]["kept"]), {"sub-1", "sub-2", "integration"})
        self.assertEqual((run / "integration/target/notes").read_text(), "keep")

    def test_cleanup_ref_collision_keeps_all_worktrees(self):
        def reserve(tree, commit, run, gpu):
            dev.git(tree, "update-ref", dev.archive_ref(run) + "/integration", self.commit)
        run, report = self.run_development(verify=reserve)
        self.assertIn("error", report["cleanup"])
        self.assertTrue((run / "integration").is_dir())
        self.assertEqual(len(list(run.glob("sub-*/worktree"))), 2)

    def test_keep_worktrees(self):
        run, report = self.run_development("--keep-worktrees")
        self.assertNotIn("cleanup", report)
        self.assertTrue((run / "integration").is_dir())
        self.assertEqual(len(list(run.glob("sub-*/worktree"))), 2)
        dev.check(run)

    def test_failed_run_is_preserved(self):
        with self.assertRaises(ValueError):
            self.run_development(verify=ValueError("test failed"))
        run, = (self.tree / "target").glob("develop-*")
        self.assertTrue((run / "integration").is_dir())
        self.assertEqual(len(list(run.glob("sub-*/worktree"))), 2)
        self.assertFalse(dev.git(self.tree, "for-each-ref", "refs/khermes"))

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
