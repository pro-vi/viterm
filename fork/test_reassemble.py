"""Run with python3 fork/test_reassemble.py. All writes use disposable Git repos."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("reassemble.sh")


class Reassembly(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.repo = Path(scratch.name).resolve()
        self.hooks = self.repo / ".git/hooks"
        self.script = self.repo / "fork/reassemble.sh"
        self.resume = self.repo / ".git/reassemble/reassemble.sh"
        self.env = {
            k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "REASSEMBLE_"))
        }
        self.env.update(GIT_ALLOW_PROTOCOL="file", GIT_EDITOR="true", GIT_MERGE_AUTOEDIT="no")
        self.git("init", "-q", "-b", "main")
        self.git("config", "core.hooksPath", str(self.hooks))
        self.git("config", "commit.gpgSign", "false")
        self.git("config", "rerere.enabled", "false")
        self.git("config", "gc.auto", "0")
        self.write("source", "base")
        self.base = self.save("base", "source")
        self.git("update-ref", "refs/remotes/upstream/main", self.base)
        for name, base in [("seed", "main"), ("parent", "main"), ("child", "unit/parent")]:
            self.switch("-c", "unit/" + name, base)
            self.write(name, name)
            self.save("add " + name, name)
        self.switch("-c", "build", "main")
        self.merge("seed")
        self.script.parent.mkdir()
        shutil.copy2(SCRIPT, self.script)
        self.write("fork/obsolete", "original")
        for name in ["AGENTS.md", "BACKLOG.md", "CLAUDE.md"]:
            self.write(name, "fork")
        self.ledger("seed")
        self.anchor = self.save(
            "checkpoint", "fork", "AGENTS.md", "BACKLOG.md", "CLAUDE.md", "PATCHES.md"
        )
        self.merge("parent")
        self.merge("child")
        self.ledger("seed", "parent", "child")
        self.build = self.save("record branches", "PATCHES.md")
        for remote in ["origin", "upstream"]:
            self.git("remote", "add", remote, str(self.repo))

    def invoke(self, *args, ok=True, **env):
        out = subprocess.run(
            args,
            check=False,
            cwd=self.repo,
            env={**self.env, **env},
            capture_output=True,
            text=True,
            timeout=90,
            stdin=subprocess.DEVNULL,
        )
        log = out.stdout + out.stderr
        if ok:
            self.assertEqual(out.returncode, 0, log)
        else:
            self.assertNotEqual(out.returncode, 0, log)
            self.assertNotIn("identical:", out.stdout)
            self.assertNotIn("Traceback", log)
        return out

    def git(self, *args):
        return self.invoke("git", *args).stdout.strip()

    def write(self, name, text):
        (self.repo / name).write_text(text + "\n")

    def save(self, label, *paths):
        self.git("status", "--short")
        self.git("add", "--", *paths)
        self.git("commit", "-qm", label)
        return self.git("rev-parse", "HEAD")

    def switch(self, *args):
        self.git("worktree", "list")
        self.git("switch", "-q", *args)

    def merge(self, name):
        self.git("worktree", "list")
        self.git("merge", "--no-ff", "-qm", f"Merge unit/{name} into build", "unit/" + name)

    def ledger(self, *names, disabled=None):
        def row(name):
            base = "unit/parent" if name == "child" else "upstream/main"
            status = "not merged" if name == disabled else "active"
            return f"| `{name}` | `unit/{name}` | `{base}` | gui | {status} | why | paths | proof |"

        self.write("PATCHES.md", "\n".join(map(row, names)) + "\n\n## Notes\n" + "x" * 160000)

    def replay(self, **kwargs):
        return self.invoke(self.script, "replay", self.anchor, **kwargs)

    def assert_original(self):
        self.assertEqual(self.git("rev-parse", "build"), self.build)

    def assert_exact(self, branch="build-next"):
        self.assert_original()
        self.assertEqual(
            self.git("rev-parse", branch + "^{tree}"), self.git("rev-parse", "build^{tree}")
        )
        merges = self.git(
            "rev-list", "--first-parent", "--reverse", "--merges", self.anchor + ".." + branch
        )
        self.assertEqual(
            [self.git("rev-parse", m + "^2") for m in merges.splitlines()],
            [self.git("rev-parse", "unit/" + u) for u in ("parent", "child")],
        )

    def test_ignored_path_cannot_be_replaced_by_a_unit_merge(self):
        self.switch("-c", "other", self.anchor)
        self.write(".git/info/exclude", "/parent")
        self.write("parent", "local")
        self.assertFalse(self.git("status", "--short"))
        self.replay(ok=False)
        self.assertEqual((self.repo / "parent").read_text(), "local\n")
        self.assertEqual(self.git("rev-parse", "HEAD"), self.anchor)
        self.assert_original()

    def test_promotion_cannot_write_inside_an_ignored_repository(self):
        self.switch("-c", "unit/more", "main")
        (self.repo / "nested").mkdir()
        self.write("nested/file", "incoming")
        self.save("new path", "nested/file")
        self.switch("build")
        self.ledger("seed", "parent", "child", "more")
        self.build = self.save("include unit", "PATCHES.md")
        self.invoke(self.script, "start")
        self.switch("build")
        self.git("init", "-q", "nested")
        self.write("nested/file", "local")
        self.write(".git/info/exclude", "/nested/")
        self.assertFalse(self.git("status", "--short"))
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()
        self.assertEqual((self.repo / "nested/file").read_text(), "local\n")

    def test_custom_target_cannot_shadow_upstream(self):
        self.replay(REASSEMBLE_TARGET="upstream/main", ok=False)
        self.assertFalse(self.git("branch", "--list", "upstream/main"))
        self.assertEqual(self.git("rev-parse", "upstream/main"), self.base)
        self.assertEqual(self.git("branch", "--show-current"), "build")
        self.assert_original()

    def test_unrelated_regular_file_is_not_a_worktree(self):
        self.replay()
        tip = self.git("rev-parse", "HEAD")
        self.switch("build")
        (self.repo / ".git/worktrees").mkdir(exist_ok=True)
        self.write(".git/worktrees/.DS_Store", "local")
        self.invoke(self.script, "promote")
        self.assertEqual(self.git("rev-parse", "build"), tip)

    def pin(self, rev):
        self.git("status", "--short")
        self.git("update-index", "--add", "--cacheinfo", f"160000,{rev},dep")
        self.git("commit", "-qm", "record dependency")

    def test_compare_shows_gitlink_changes_even_when_ignored(self):
        self.switch("-c", "unit/pin", "main")
        self.pin(self.base)
        self.switch("build")
        self.merge("pin")
        self.ledger("seed", "parent", "child", "pin")
        self.build = self.save("include pin", "PATCHES.md")
        self.switch("unit/pin")
        self.pin(self.anchor)
        self.switch("build")
        self.git("config", "diff.ignoreSubmodules", "all")
        self.invoke(self.script, "start")
        self.assertNotEqual(self.git("rev-parse", "HEAD:dep"), self.git("rev-parse", "build:dep"))
        output = self.invoke(self.script, "compare").stdout
        self.assertNotIn("identical:", output)
        self.assertIn("dep", output)

    def test_ignored_file_at_new_submodule_survives(self):
        self.switch("-c", "unit/pin", "main")
        self.pin(self.base)
        self.switch("build")
        self.ledger("seed", "parent", "child", "pin")
        self.build = self.save("include pin", "PATCHES.md")
        self.git("config", "diff.ignoreSubmodules", "all")
        self.invoke(self.script, "start")
        self.switch("build")
        self.write(".git/info/exclude", "/dep")
        self.write("dep", "local")
        self.assertFalse(self.git("status", "--short"))
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()
        self.assertEqual((self.repo / "dep").read_text(), "local\n")

    def add_dependency(self):
        source = self.repo / ".git/module-source"
        self.git("init", "-q", "-b", "main", str(source))
        self.git("-C", source, "config", "core.hooksPath", os.devnull)
        self.git("-C", source, "config", "commit.gpgSign", "false")
        tips = []
        for label in ["base", "left", "right", "other"]:
            if tips:
                self.git("-C", source, "worktree", "list")
                self.git("-C", source, "switch", "-qc", label, tips[0])
            (source / "file").write_text(label)
            self.git("-C", source, "status", "--short")
            self.git("-C", source, "add", "file")
            self.git("-C", source, "commit", "-qm", label)
            tips.append(self.git("-C", source, "rev-parse", "HEAD"))
        self.git("-C", source, "worktree", "list")
        self.git("-C", source, "switch", "-q", "main")
        self.git("submodule", "add", "-q", str(source), "dep")
        self.save("include module", ".gitmodules", "dep")
        return tips

    def deleted_module(self, change=False):
        self.switch("main")
        _, left, right, other = self.add_dependency()
        self.switch("-c", "unit/left", "main")
        self.pin(left)
        self.switch("-c", "unit/right", "main")
        self.pin(right)
        self.switch("build")
        self.merge("left")
        self.invoke("git", "merge", "--no-ff", "unit/right", ok=False)
        self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U"), "dep")
        self.git("update-index", "--force-remove", "--", "dep")
        self.git("status", "--short")
        self.git("commit", "-qm", "Merge unit/right into build")
        self.ledger("left", "right")
        self.build = self.save("record resolution", "PATCHES.md")
        if change:
            self.switch("unit/left")
            self.pin(other)
            self.switch("build")
        self.assertTrue((self.repo / "dep/.git").is_file())
        self.git("-C", "dep", "config", "core.excludesFile", str(self.repo / ".git/ignore"))
        self.write(".git/ignore", "/ignored")
        self.write("dep/ignored", "local")
        self.assertFalse(self.git("-C", "dep", "status", "--short"))
        # Leave the checkout at the first parent's pin. A checkout at a
        # different commit can make git rm refuse before it removes data.
        self.git("-C", "dep", "worktree", "list")
        self.git("-C", "dep", "switch", "--detach", self.git("rev-parse", "unit/left:dep"))

    def test_deleted_submodule_leaves_initialized_checkout_in_place(self):
        self.deleted_module()
        self.invoke(self.script, "start")
        self.assertFalse(self.git("ls-files", "dep"))
        self.assertTrue((self.repo / "dep/.git").is_file())
        self.assertEqual((self.repo / "dep/ignored").read_text(), "local\n")
        self.assert_original()

    def test_changed_submodule_conflict_pauses_despite_ignore_setting(self):
        self.deleted_module(change=True)
        self.git("config", "diff.ignoreSubmodules", "all")
        failed = self.invoke(self.script, "start", ok=False)
        self.assertEqual(failed.returncode, 2)
        self.assertTrue(self.git("ls-files", "-u", "dep"))
        self.assertEqual((self.repo / "dep/ignored").read_text(), "local\n")
        self.assert_original()

    def test_late_submodule_edit_refuses_promotion_even_when_ignored(self):
        self.switch("-c", "unit/pin", "main")
        self.add_dependency()
        self.switch("build")
        self.merge("pin")
        self.ledger("seed", "parent", "child", "pin")
        self.build = self.save("include pin", "PATCHES.md")
        self.replay()
        self.switch("build")
        self.git("config", "submodule.dep.ignore", "all")
        self.write(
            ".git/hooks/reference-transaction",
            "#!/bin/sh\n"
            'if [ "$1" = prepared ]; then\n'
            "  while read -r old new ref; do\n"
            '    if [ "$ref" = refs/heads/build ] && [ "$old" != "$new" ]; then\n'
            "      echo late > dep/file\n"
            "    fi\n"
            "  done\n"
            "fi",
        )
        (self.hooks / "reference-transaction").chmod(0o700)
        self.invoke(self.script, "promote", ok=False)
        self.assertEqual((self.repo / "dep/file").read_text(), "late\n")
        self.assert_original()

    def advance_child(self, label, merge=True, fixup=True):
        self.switch("unit/child")
        self.write("child", label)
        self.git("status", "--short")
        self.git("add", "--", "child")
        args = ["--fixup=HEAD"] if fixup else ["-m", label]
        self.git("commit", "-q", *args)
        new = self.git("rev-parse", "HEAD")
        self.switch("build")
        if merge:
            self.merge("child")
            self.build = self.git("rev-parse", "HEAD")
        return new

    def test_replay_includes_later_fixup_merges(self):
        original = self.git("rev-parse", "unit/child")
        first = self.advance_child("first")
        second = self.advance_child("second")
        self.replay()
        self.assert_original()
        self.assertEqual(self.git("rev-parse", "HEAD^{tree}"), self.git("rev-parse", "build^{tree}"))
        merges = self.git(
            "rev-list", "--parents", "--first-parent", "--merges", "--reverse",
            self.anchor + "..HEAD",
        ).splitlines()
        self.assertEqual(
            [row.split()[2:] for row in merges],
            [[self.git("rev-parse", "unit/parent")], [original], [first], [second]],
        )

    def test_replay_refuses_a_fixup_missing_from_build(self):
        self.advance_child("first")
        self.advance_child("only on unit", merge=False)
        result = self.replay(ok=False)
        self.assertIn("unexpected or missing fixup merge", result.stderr)
        self.assertFalse(self.git("branch", "--list", "build-next"))
        self.assert_original()

    def test_unrelated_merge_does_not_stand_in_for_a_fixup(self):
        self.advance_child("only on unit", merge=False)
        self.switch("-c", "unit/other", "main")
        self.write("unrelated", "data")
        self.save("unrelated", "unrelated")
        self.switch("build")
        self.merge("other")
        self.build = self.git("rev-parse", "HEAD")
        result = self.replay(ok=False)
        self.assertIn("unexpected or missing fixup merge", result.stderr)
        self.assertFalse(self.git("branch", "--list", "build-next"))
        self.assert_original()

    def test_ordinary_extra_unit_commit_is_not_a_fixup(self):
        self.advance_child("separate change", fixup=False)
        result = self.replay(ok=False)
        self.assertIn("the recorded merge differs from unit/child", result.stderr)
        self.assertFalse(self.git("branch", "--list", "build-next"))
        self.assert_original()

    def test_rebased_unit_reuses_its_own_resolution(self):
        self.conflict()
        self.resolve()
        self.invoke(self.resume, "continue")
        self.switch("build")
        self.invoke(self.script, "promote")
        # The later merge mentions the first conflict partner in its body.
        self.switch("-c", "unit/later", "main")
        self.write("later", "later")
        self.save("later", "later")
        self.switch("build")
        self.git("worktree", "list")
        self.git(
            "merge",
            "--no-ff",
            "-qm",
            "Merge unit/later into build",
            "-m",
            "Keep unit/right behavior.",
            "unit/later",
        )
        self.ledger("left", "right", "parent", "child", "later")
        self.build = self.save("record later", "PATCHES.md")
        self.switch("unit/right")
        tree = self.git("rev-parse", "HEAD^{tree}")
        revised = self.git("commit-tree", tree, "-p", self.base, "-m", "rebased unit")
        self.git("update-ref", "HEAD", revised, self.git("rev-parse", "HEAD"))
        self.switch("build")
        self.invoke(self.script, "start")
        self.assertEqual(
            self.git("rev-parse", "HEAD^{tree}"), self.git("rev-parse", "build^{tree}")
        )
        self.assert_original()

    def test_retry_after_a_blocked_next_merge(self):
        self.conflict()
        tip = self.resolve()
        self.write("parent", "local")
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual(self.git("rev-parse", "HEAD"), tip)
        self.assertTrue(self.resume.is_file())
        self.assertEqual((self.repo / "parent").read_text(), "local\n")
        (self.repo / "parent").rename(self.repo / "saved")
        self.invoke(self.resume, "continue")
        self.assertEqual(self.git("rev-parse", "HEAD~2^2"), self.git("rev-parse", "unit/parent"))
        self.assertEqual((self.repo / "saved").read_text(), "local\n")
        self.assert_original()

    def test_detached_rebase_still_owns_candidate(self):
        self.replay()
        self.switch("build")
        self.git("worktree", "list")
        work = self.repo / ".git/rebasing"
        self.git("worktree", "add", "-q", str(work), "build-next")
        tip = self.git("rev-parse", "build-next")
        try:
            self.invoke("git", "-C", work, "rebase", "--exec", "false", self.anchor, ok=False)
            self.assertFalse(self.git("-C", str(work), "branch", "--show-current"))
            git_dir = Path(self.git("-C", str(work), "rev-parse", "--absolute-git-dir"))
            self.assertEqual(
                (git_dir / "rebase-merge/head-name").read_text().strip(), "refs/heads/build-next"
            )
            self.invoke(self.script, "promote", ok=False)
            self.assert_original()
            self.assertEqual(self.git("rev-parse", "build-next"), tip)
        finally:
            if not self.git("branch", "--list", "build-next"):
                self.git("update-ref", "refs/heads/build-next", tip, "")
            self.git("-C", str(work), "status", "--short")
            self.git("-C", str(work), "rebase", "--abort")
            self.assertFalse(self.git("-C", str(work), "status", "--short"))
            self.git("worktree", "remove", str(work))

    def test_submodule_revision_changes_do_not_look_like_staged_work(self):
        source = self.repo / ".git/dependency"
        self.git("init", "-q", "-b", "main", str(source))
        self.git("-C", str(source), "config", "core.hooksPath", os.devnull)
        self.git("-C", str(source), "config", "commit.gpgSign", "false")
        for text in ["old", "new"]:
            (source / "file").write_text(text)
            self.git("-C", str(source), "status", "--short")
            self.git("-C", str(source), "add", "file")
            self.git("-C", str(source), "commit", "-qm", text)
        before = self.git("-C", str(source), "rev-parse", "HEAD^")
        now = self.git("-C", str(source), "rev-parse", "HEAD")
        self.switch("main")
        self.git("submodule", "add", "-q", str(source), "dep")
        self.git("-C", "dep", "worktree", "list")
        self.git("-C", "dep", "switch", "-q", "--detach", before)
        old_base = self.save("add submodule", ".gitmodules", "dep")
        self.git("-C", "dep", "worktree", "list")
        self.git("-C", "dep", "switch", "-q", "--detach", now)
        self.save("bump submodule", "dep")
        self.switch("-c", "unit/next", "main")
        self.write("next", "new")
        self.save("unit on newer main", "next")
        self.git("-C", "dep", "worktree", "list")
        self.git("-C", "dep", "switch", "-q", "--detach", before)
        self.switch("build")
        self.git("worktree", "list")
        self.git("merge", "--no-ff", "-qm", "take prior base", old_base)
        self.ledger("next")
        self.build = self.save("new ledger", "PATCHES.md")
        self.assertFalse(self.git("status", "--short"))
        self.invoke(self.script, "start")
        self.assertEqual(self.git("rev-parse", "HEAD:dep"), now)
        self.assertEqual(self.git("-C", "dep", "rev-parse", "HEAD"), before)
        self.assert_original()
        self.switch("build")
        self.invoke(self.script, "promote")
        self.assertEqual(self.git("rev-parse", "build:dep"), now)
        self.assertEqual(self.git("-C", "dep", "rev-parse", "HEAD"), before)

    def independent_remotes(self):
        for name in ["upstream", "origin"]:
            remote = self.repo / ".git" / (name + ".git")
            self.git("init", "--bare", "-q", str(remote))
            self.git("remote", "set-url", name, str(remote))
        self.git("update-ref", "-d", "refs/remotes/upstream/main", self.base)

    def test_compare_remembers_explicit_upstream_for_rewritten_unit(self):
        self.independent_remotes()
        self.git("push", "-q", "origin", "unit/seed")
        self.switch("main")
        self.write("fresh", "main")
        changed = self.save("moved upstream", "fresh")
        self.switch("unit/seed")
        self.git("rebase", changed)
        self.switch("build")
        self.ledger("seed")
        self.build = self.save("only seed", "PATCHES.md")
        self.invoke(self.script, "start", REASSEMBLE_BASE=changed)
        self.assertFalse(self.git("branch", "-r", "--list", "upstream/main"))
        result = self.invoke(self.script, "compare")
        self.assertNotIn("MISSING", result.stdout)
        self.assert_original()

    def test_target_cannot_shadow_a_remote_only_unit(self):
        self.independent_remotes()
        self.git("push", "-q", "upstream", "main")
        self.git("push", "-q", "origin", "unit/child")
        self.git("update-ref", "-d", "refs/heads/unit/child", self.git("rev-parse", "unit/child"))
        self.invoke(self.script, "start", REASSEMBLE_TARGET="unit/child", ok=False)
        self.assertEqual(self.git("branch", "--show-current"), "build")
        self.assertFalse(self.git("branch", "--list", "unit/child"))
        self.assert_original()

    def file_directory(self, file_first):
        first, second = ("file", "folder") if file_first else ("folder", "file")
        self.switch("-c", "unit/file", "main")
        self.write("colliding", "file side")
        self.save("file", "colliding")
        self.switch("-c", "unit/folder", "main")
        (self.repo / "colliding").mkdir()
        self.write("colliding/data", "directory side")
        self.save("folder", "colliding/data")
        self.switch("build")
        self.merge(first)
        self.invoke("git", "merge", "--no-ff", "unit/" + second, ok=False)
        unmerged = self.git("diff", "--name-only", "--diff-filter=U")
        self.assertTrue(unmerged.startswith("colliding~"), unmerged)
        self.git("status", "--short")
        (self.repo / "colliding/data").unlink()
        self.git("add", "-u", "--", "colliding/data")
        (self.repo / "colliding").rmdir()
        (self.repo / unmerged).rename(self.repo / "colliding")
        self.save(f"Merge unit/{second} into build", unmerged, "colliding")
        self.ledger(first, second)
        self.build = self.save("new ledger", "PATCHES.md")
        if file_first:
            self.switch("unit/file")
            self.write("colliding", "new file side")
            self.save("change input", "colliding")
            self.switch("build")
        result = self.invoke(self.script, "start", ok=False)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertTrue(self.git("ls-files", "-u"))
        self.assert_original()

    def test_synthetic_conflict_name_does_not_authorize_file_deletion(self):
        self.file_directory(True)

    def test_synthetic_conflict_name_does_not_authorize_directory_deletion(self):
        self.file_directory(False)

    def test_replay_and_promote(self):
        self.replay()
        self.assert_exact()
        self.invoke(self.script, "compare")
        result = self.git("rev-parse", "build-next")
        self.switch("build")
        self.invoke(self.script, "promote")
        self.assertEqual(self.git("rev-parse", "build"), result)
        self.assertEqual(self.git("status", "--porcelain"), "")
        self.assertFalse(self.git("branch", "--list", "build-next"))

    def test_removed_and_renamed_fork_files(self):
        self.git("mv", "fork/obsolete", "fork/replacement")
        self.build = self.save("rename probe", "fork")
        self.replay()
        self.assertFalse((self.repo / "fork/obsolete").exists())
        self.assert_exact()

    def test_failed_checkout_cannot_resume(self):
        self.git("rm", "-q", "fork/obsolete")
        self.build = self.save("remove probe", "PATCHES.md")
        self.write("fork/obsolete", "private")
        self.replay(ok=False)
        self.assertFalse(self.git("branch", "--list", "build-next"))
        (self.repo / "fork/obsolete").rename(self.repo / "kept")
        self.invoke(self.script, "continue", ok=False)
        self.assertFalse(self.resume.exists())
        self.assert_original()
        self.replay()
        self.assert_exact()
        self.assertEqual((self.repo / "kept").read_text(), "private\n")

    def test_untracked_collision_cannot_skip_a_merge(self):
        self.switch("-c", "other", self.anchor)
        self.write("parent", "private")
        self.replay(ok=False)
        self.assertEqual((self.repo / "parent").read_text(), "private\n")
        (self.repo / "parent").rename(self.repo / "kept")
        self.invoke(self.script, "continue", ok=False)
        self.assertEqual(self.git("rev-parse", "build-next"), self.anchor)
        self.assert_original()

    def test_unlisted_parent_hidden_in_history(self):
        before_child = self.git("rev-parse", "build~2")
        self.ledger("seed", "child")
        self.build = self.save("incomplete ledger", "PATCHES.md")
        self.invoke(self.script, "check", ok=False)
        self.invoke(self.script, "replay", before_child, ok=False)
        self.assertFalse(self.git("branch", "--list", "build-next"))

    def test_explicit_base_and_missing_upstream(self):
        self.invoke(self.script, "replay", self.anchor, REASSEMBLE_BASE="bad-ref", ok=False)
        self.git("update-ref", "-d", "refs/remotes/upstream/main", self.base)
        error = self.replay(ok=False)
        self.assertIn("REASSEMBLE_BASE", error.stderr)
        self.replay(REASSEMBLE_BASE="main")
        self.assert_exact()

    def test_two_pauses_keep_the_correct_queue(self):
        self.conflict()
        self.resolve()
        self.invoke(self.resume, "continue")
        self.switch("build")
        self.invoke(self.script, "promote")
        self.assertFalse(self.resume.exists())
        self.switch("unit/right")
        self.write("source", "updated")
        self.save("new right hand side", "source")
        self.switch("-c", "unit/third", "main")
        self.write("source", "third")
        self.save("third", "source")
        self.switch("build")
        self.ledger("left", "right", "third", "parent", "child")
        self.build = self.save("change prerequisites", "PATCHES.md")
        self.assertEqual(self.invoke(self.script, "start", ok=False).returncode, 2)
        self.assertEqual(self.git("rev-parse", "MERGE_HEAD"), self.git("rev-parse", "unit/right"))
        self.resolve()
        self.assertEqual(self.invoke(self.resume, "continue", ok=False).returncode, 2)
        self.assertEqual(self.git("rev-parse", "MERGE_HEAD"), self.git("rev-parse", "unit/third"))
        self.write("source", "third resolution")
        self.save("Merge unit/third after unit/right", "source")
        self.invoke(self.resume, "continue")
        self.assertEqual(
            self.git("rev-list", "--count", "--first-parent", "--merges", "main..HEAD"), "5"
        )
        self.assertEqual((self.repo / "source").read_text(), "third resolution\n")
        self.assert_original()

    def test_rejection_cannot_be_promoted(self):
        self.write("source", "unexpected direct edit")
        self.build = self.save("modify outside a merge", "source")
        self.replay(ok=False)
        self.switch("build")
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()

    def test_changed_target_cannot_be_promoted(self):
        self.replay()
        self.write("source", "later")
        self.save("change target", "source")
        self.switch("build")
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()

    def test_advanced_build_cannot_be_overwritten(self):
        self.replay()
        self.switch("build")
        self.write("additional", "keep me")
        self.build = self.save("concurrent change", "additional")
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()

    def test_moved_unit_invalidates_promotion(self):
        self.replay()
        self.switch("unit/child")
        self.write("child", "advanced")
        self.save("change unit", "child")
        self.switch("build")
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()

    def conflict(self, target="build-next"):
        # Introduce a genuine content conflict before the two dependent units.
        self.switch("-c", "unit/left", "main")
        self.write("source", "left")
        self.save("left", "source")
        self.switch("-c", "unit/right", "main")
        self.write("source", "right")
        self.save("right", "source")
        self.switch("build")
        self.ledger("left", "right", "parent", "child")
        self.build = self.save("changed units", "PATCHES.md")
        stopped = self.invoke(self.script, "start", REASSEMBLE_TARGET=target, ok=False)
        self.assertEqual(stopped.returncode, 2, stopped.stdout + stopped.stderr)
        self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U"), "source")
        self.assertEqual(self.git("rev-parse", "MERGE_HEAD"), self.git("rev-parse", "unit/right"))
        self.assertTrue(self.resume.is_file())

    def resolve(self):
        self.write("source", "combined")
        return self.save("merge unit/right: reconcile unit/left", "source")

    def test_verified_resolution_retains_custom_target(self):
        self.conflict("trial-build")
        self.resolve()
        result = self.invoke(self.resume, "continue")
        self.assertIn("trial-build", result.stdout)
        self.assertEqual(self.git("branch", "--show-current"), "trial-build")
        self.assertEqual(
            self.git("rev-list", "--first-parent", "--merges", "--count", "main..HEAD"), "4"
        )
        self.assert_original()
        self.switch("build")
        self.invoke(self.script, "promote", REASSEMBLE_TARGET="trial-build")
        self.assertEqual((self.repo / "source").read_text(), "combined\n")
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_abort_cannot_be_accepted_as_a_resolution(self):
        self.conflict()
        self.git("merge", "--abort")
        before = self.git("rev-parse", "HEAD")
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual(self.git("rev-parse", "HEAD"), before)
        self.assert_original()

    def test_wrong_branch_and_local_edits_stay_untouched(self):
        self.conflict()
        tip = self.resolve()
        self.switch("build")
        self.write("BACKLOG.md", "unsaved")
        self.write("local", "other session")
        self.git("add", "local")
        before = self.git("write-tree")
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual((self.repo / "BACKLOG.md").read_text(), "unsaved\n")
        self.assertEqual(self.git("write-tree"), before)
        self.assertEqual(self.git("rev-parse", "build-next"), tip)
        self.assert_original()

    def test_dirty_target_refuses_resume(self):
        self.conflict()
        tip = self.resolve()
        self.write("local", "staged")
        self.git("add", "local")
        before = self.git("write-tree")
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual(self.git("write-tree"), before)
        self.assertEqual(self.git("rev-parse", "HEAD"), tip)
        self.assert_original()

    def test_changed_queued_unit_refuses_resume(self):
        self.conflict()
        tip = self.resolve()
        self.git(
            "update-ref", "refs/heads/unit/child", self.base, self.git("rev-parse", "unit/child")
        )
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual(self.git("rev-parse", "HEAD"), tip)
        self.assert_original()

    def test_inactive_parent_at_checkpoint(self):
        self.switch("-c", "trial-source", "build~2")
        self.ledger("seed", "parent", disabled="parent")
        anchor = self.save("inactive parent", "PATCHES.md")
        self.merge("child")
        self.ledger("seed", "parent", "child", disabled="parent")
        tip = self.save("add dependent child", "PATCHES.md")
        self.git("update-ref", "refs/heads/build", tip, self.build)
        self.switch("build")
        self.invoke(self.script, "replay", anchor, ok=False)
        self.assertFalse(self.git("branch", "--list", "build-next"))

    def test_no_merge_is_not_one_merge(self):
        self.ledger("seed", "parent", "child", "extra")
        self.save("ledger only", "PATCHES.md")
        error = self.invoke(self.script, "replay", self.build, ok=False)
        self.assertIn("expected one merge", error.stderr)
        self.assertFalse(self.git("branch", "--list", "build-next"))

    def check_unrelated_merge(self, first, second):
        self.conflict()
        self.git("merge", "--abort")
        tip = self.git("commit-tree", "HEAD^{tree}", "-p", first, "-p", second, "-m", "unrelated")
        self.git("update-ref", "HEAD", tip, self.git("rev-parse", "HEAD"))
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual(self.git("rev-parse", "HEAD"), tip)
        self.assert_original()

    def test_resume_rejects_a_different_first_parent(self):
        self.check_unrelated_merge("unit/child", "unit/right")

    def test_resume_rejects_a_different_second_parent(self):
        self.check_unrelated_merge("HEAD", "unit/child")

    def test_unstaged_change_refuses_resume_then_allows_clean_retry(self):
        self.conflict("candidate")
        tip = self.resolve()
        self.write("source", "local draft")
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual((self.repo / "source").read_text(), "local draft\n")
        self.assertEqual(self.git("rev-parse", "HEAD"), tip)
        self.write("source", "combined")
        self.invoke(self.resume, "continue", REASSEMBLE_TARGET="other", ok=False)
        self.invoke(self.resume, "continue")
        self.assertIn("candidate", self.invoke(self.script, "compare").stdout)
        self.assert_original()

    def test_cancellation_cannot_publish_a_partial_target(self):
        # Stop the command after the first merge, while Git runs its own hook.
        hook = self.hooks / "post-merge"
        release = self.repo / ".git/release"
        os.mkfifo(release)
        hook.write_text("#!/bin/sh\necho after-merge\nread -r signal < .git/release\n")
        hook.chmod(0o700)
        with subprocess.Popen(
            [self.script, "replay", self.anchor],
            cwd=self.repo,
            env=self.env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        ) as proc:
            for line in proc.stdout:
                if line.strip() == "after-merge":
                    proc.terminate()
                    break
            else:
                self.fail("merge hook never ran")
            release.write_text("done\n")
            proc.communicate(timeout=30)
            self.assertNotEqual(proc.returncode, 0)
        # A broken continuation may start the next merge. Only the first
        # merge is meant to block here.
        hook.unlink()
        self.assertEqual(self.git("rev-parse", "HEAD^2"), self.git("rev-parse", "unit/parent"))
        self.invoke(self.script, "continue", ok=False)
        self.switch("build")
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()

    def test_unchanged_conflict_can_resolve_to_deletion(self):
        for name in ["one", "two"]:
            self.switch("-c", "unit/" + name, "main")
            self.write("source", name)
            self.save(name, "source")
        self.switch("build")
        self.merge("one")
        self.invoke("git", "merge", "--no-ff", "unit/two", ok=False)
        self.assertEqual(self.git("diff", "--name-only", "--diff-filter=U"), "source")
        (self.repo / "source").unlink()
        self.save("Merge unit/two into build", "source")
        self.ledger("seed", "parent", "child", "one", "two")
        self.build = self.save("record both", "PATCHES.md")
        self.replay()
        self.assertFalse((self.repo / "source").exists())
        self.assertEqual(
            self.git("rev-parse", "HEAD^{tree}"), self.git("rev-parse", "build^{tree}")
        )

    def test_promotion_preserves_colliding_untracked_path(self):
        self.switch("-c", "unit/added", "main")
        self.write("added", "unit file")
        self.save("new path", "added")
        self.switch("build")
        self.ledger("seed", "parent", "child", "added")
        self.build = self.save("add unit", "PATCHES.md")
        self.invoke(self.script, "start")
        candidate = self.git("rev-parse", "HEAD")
        self.switch("build")
        self.write("added", "private")
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()
        self.assertEqual((self.repo / "added").read_text(), "private\n")
        self.assertEqual(self.git("rev-parse", "build-next"), candidate)
        (self.repo / "added").rename(self.repo / "saved")
        self.invoke(self.script, "promote")
        self.assertEqual((self.repo / "added").read_text(), "unit file\n")
        self.assertEqual((self.repo / "saved").read_text(), "private\n")
        self.assertEqual(self.git("rev-parse", "HEAD"), candidate)

    def test_paused_merge_refuses_a_moved_build(self):
        self.conflict()
        candidate = self.resolve()
        self.switch("build")
        self.write("BACKLOG.md", "another change")
        self.build = self.save("concurrent commit", "BACKLOG.md")
        self.switch("build-next")
        self.invoke(self.resume, "continue", ok=False)
        self.assertEqual(self.git("rev-parse", "HEAD"), candidate)
        self.assert_original()

    def test_failed_commit_does_not_authorize_continue(self):
        hook = self.hooks / "pre-merge-commit"
        hook.write_text("#!/bin/sh\nexit 1\n")
        hook.chmod(0o700)
        rejected = self.replay(ok=False)
        self.assertNotEqual(rejected.returncode, 2)
        self.assertFalse(self.resume.exists())
        self.assertEqual(self.git("rev-parse", "build-next"), self.anchor)
        self.assert_original()

    def colliding_ignored_file(self, path):
        self.switch("-c", "unit/more", "main")
        (self.repo / "parent-dir").mkdir()
        self.write("parent-dir/new", "child")
        self.write("plain", "incoming")
        self.write("folder", "incoming")
        self.save("add files", "parent-dir/new", "plain", "folder")
        self.switch("build")
        self.ledger("seed", "parent", "child", "more")
        self.build = self.save("new unit", "PATCHES.md")
        self.invoke(self.script, "start")
        self.switch("build")
        self.write(".git/info/exclude", "/plain\n/parent-dir\n/folder/")
        local = self.repo / path
        local.parent.mkdir(exist_ok=True)
        self.write(path, "ignored")
        self.assertFalse(self.git("status", "--short"))
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()
        self.assertEqual(local.read_text(), "ignored\n")
        local.rename(self.repo / ".git" / local.name)
        self.invoke(self.script, "promote")
        self.assertEqual((self.repo / "plain").read_text(), "incoming\n")

    def test_ignored_file_survives_promotion(self):
        self.colliding_ignored_file("plain")

    def test_ignored_file_above_new_path_survives_promotion(self):
        self.colliding_ignored_file("parent-dir")

    def test_ignored_file_under_new_path_survives_promotion(self):
        self.colliding_ignored_file("folder/nested")

    def test_late_edit_aborts_prepared_promotion(self):
        self.replay()
        tip = self.git("rev-parse", "build-next")
        self.switch("build")
        hook = self.hooks / "reference-transaction"
        hook.write_text(
            "#!/bin/sh\n"
            'if [ "$1" = prepared ]; then\n'
            "  while read -r old new ref; do\n"
            '    if [ "$ref" = refs/heads/build ] && [ "$old" != "$new" ]; then\n'
            '      echo "late draft" > BACKLOG.md\n'
            "    fi\n"
            "  done\n"
            "fi\n"
        )
        hook.chmod(0o700)
        self.invoke(self.script, "promote", ok=False)
        self.assert_original()
        self.assertEqual(self.git("rev-parse", "build-next"), tip)
        self.assertEqual((self.repo / "BACKLOG.md").read_text(), "late draft\n")

    def test_staged_files_block_promotion_and_survive(self):
        self.replay()
        candidate = self.git("rev-parse", "HEAD")
        self.switch("build")
        self.write("other", "pending work")
        self.git("add", "other")
        staged = self.git("write-tree")
        self.invoke(self.script, "promote", ok=False)
        self.assertEqual(self.git("write-tree"), staged)
        self.assertEqual(self.git("rev-parse", "build-next"), candidate)
        self.assert_original()

    def test_checked_out_target_is_protected(self):
        self.replay()
        self.switch("build")
        candidate = self.git("rev-parse", "build-next")
        self.git("worktree", "list")
        work = self.repo / ".git/other"
        self.git("worktree", "add", "-q", str(work), "build-next")
        try:
            self.invoke(self.script, "promote", ok=False)
            self.assert_original()
            self.assertEqual(self.git("rev-parse", "build-next"), candidate)
        finally:
            self.assertFalse(self.git("-C", str(work), "status", "--short"))
            self.git("worktree", "remove", str(work))


if __name__ == "__main__":
    unittest.main()
