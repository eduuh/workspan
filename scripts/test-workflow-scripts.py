#!/usr/bin/env python3
"""The shell scripts skills call instead of spelling out mechanical steps."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]
BIN = REPO / "config/workflow/bin"
JOBS = REPO / "config/jobs"
NOREPLY = "1+t@users.noreply.github.com"


class RunnerRoutingTests(unittest.TestCase):
    def test_self_hosted_defaults_require_station_not_retired_contabo(self):
        workflows = REPO / ".github/workflows"
        selectors = [
            line
            for path in workflows.glob("*.yml")
            for line in path.read_text().splitlines()
            if "runs-on:" in line and "fromJSON(" in line and "CI_RUNNER" in line
        ]
        self.assertTrue(selectors)
        station = {"self-hosted", "Linux", "X64", "bn-ci", "station"}
        contabo = {"self-hosted", "Linux", "X64", "bn-ci", "contabo"}
        for selector in selectors:
            with self.subTest(selector=selector):
                labels = set(json.loads(re.search(r"\|\| '(\[[^']+\])'", selector)[1]))
                self.assertTrue(labels.issubset(station), labels)
                self.assertFalse(labels.issubset(contabo), labels)


class ScriptTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.bin = self.root / "fakebin"
        self.bin.mkdir()
        self.calls = self.root / "calls"
        self.env = {
            **os.environ,
            "HOME": str(self.root),
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "t",
            "GIT_COMMITTER_NAME": "t",
            "BN_NOREPLY_EMAIL": NOREPLY,
            "CALLS": str(self.calls),
            "PATH": f"{self.bin}:{os.environ['PATH']}",
        }
        self.env.pop("TMUX", None)
        self.env.pop("TMUX_PANE", None)
        # A fake workspan that logs every call and answers the few reads the scripts make.
        self.fake(
            "workspan",
            """#!/bin/sh
# Commands ported to Rust answer as an older binary would (unknown, exit 2), so these tests
# cover the shims' shell fallback; the Rust side has its own tests.
case "$1 $2" in "wt stow-check"|pr-packet*) exit 2 ;; esac
printf '%s\\n' "$*" >> "$CALLS"
case "$1 $2" in
  "discover "*|"discover") printf 'r/b: thing\\n  task context: x\\nnext: workspan task doc t7\\n' ;;
  "plan next") echo "2/3 write it" ;;
  "task doc") echo "$HOME/t7.md" ;;
esac
exit 0
""",
        )

    def fake(self, name, body):
        path = self.bin / name
        path.write_text(body)
        path.chmod(0o755)

    def run_(self, args, cwd=None, **env):
        return subprocess.run(
            args,
            cwd=cwd or self.root,
            env={**self.env, **env},
            capture_output=True,
            text=True,
            timeout=60,
        )

    def git(self, *args, cwd):
        subprocess.run(
            ["git", "-c", f"user.email={NOREPLY}", *args],
            cwd=cwd,
            env={**self.env, "GIT_AUTHOR_EMAIL": NOREPLY, "GIT_COMMITTER_EMAIL": NOREPLY},
            check=True,
            capture_output=True,
        )

    def repo(self, github=True):
        """A clone of a local origin, on branch feat, level with main."""
        origin = self.root / "origin.git"
        work = self.root / "work"
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", str(origin)], check=True)
        subprocess.run(["git", "clone", "-q", str(origin), str(work)], env=self.env, check=True,
                       capture_output=True)
        self.git("checkout", "-qb", "main", cwd=work)
        self.git("commit", "-q", "--allow-empty", "-m", "base", cwd=work)
        self.git("push", "-q", "origin", "main", cwd=work)
        self.git("remote", "set-head", "origin", "main", cwd=work)
        self.git("checkout", "-qb", "feat", cwd=work)
        if github:
            # The noreply gate only judges GitHub origins; push still goes to the local bare repo.
            self.git("remote", "set-url", "origin", "https://github.com/x/y.git", cwd=work)
            self.git("remote", "set-url", "--push", "origin", str(origin), cwd=work)
        return work


class CiSandboxCleanupTests(ScriptTest):
    def step(self, name):
        source = (REPO / ".github/workflows/ci.yml").read_text()
        block = source.split(f"      - name: {name}\n", 1)[1]
        lines = block.split("        run: |\n", 1)[1].splitlines()
        body = []
        for line in lines:
            if line.strip() and not line.startswith(" " * 10):
                break
            body.append(line[10:])
        return "\n".join(body)

    def setUp(self):
        super().setUp()
        self.fake("tmux", '#!/bin/sh\nprintf "tmux:%s:%s:%s\\n" "$TMUX_TMPDIR" '
                  '"${TMUX-unset}" "${TMUX_PANE-unset}" >> "$CALLS"\n')
        self.fake("rm", '#!/bin/sh\nprintf "rm:%s\\n" "$*" >> "$CALLS"\n')
        self.runner = self.root / "runner temp"
        self.runner.mkdir()
        self.job = self.runner / "workspan-e2e.fixture"
        self.job.mkdir()
        self.foreign = self.root / "shared" / "bn-e2e-foreign"
        self.foreign.mkdir(parents=True)

    def sweep(self, root):
        return self.run_(["bash", "-e", "-c", self.step("Sweep leaked sandboxes")],
                         RUNNER_TEMP=str(self.runner), BN_E2E_TMPDIR=str(root),
                         TMPDIR=str(self.foreign.parent), TMUX="host-socket",
                         TMUX_PANE="%123", BASH_ENV=os.devnull)

    def test_sweep_targets_only_the_recorded_job_not_ambient_temp(self):
        owned = self.job / "bn-e2e-owned"
        owned.mkdir()
        r = self.sweep(self.job)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls.read_text().splitlines(), [
            f"tmux:{owned}/tmux:unset:unset", f"rm:-rf -- {owned}",
        ])
        self.assertTrue(self.foreign.is_dir())

    def test_uninitialized_or_foreign_root_cannot_trigger_cleanup(self):
        for root, code in (("", 0), (str(self.foreign.parent), 1)):
            with self.subTest(root=root):
                r = self.sweep(root)
                self.assertEqual(r.returncode, code, r.stderr)
                self.assertFalse(self.calls.exists())

    def test_isolation_records_a_new_private_root(self):
        destination = self.root / "github-env"
        r = self.run_(["bash", "-e", "-c", self.step("Isolate E2E temporary files")],
                      RUNNER_TEMP=str(self.runner), GITHUB_ENV=str(destination),
                      TMPDIR=str(self.foreign.parent), BASH_ENV=os.devnull)
        self.assertEqual(r.returncode, 0, r.stderr)
        recorded = dict(line.split("=", 1) for line in destination.read_text().splitlines())
        root = Path(recorded["BN_E2E_TMPDIR"])
        self.assertEqual(root.parent, self.runner)
        self.assertEqual(recorded["TMPDIR"], str(root))
        self.assertTrue(root.is_dir())
        self.assertEqual(root.stat().st_mode & 0o777, 0o700)

    def test_linked_sandbox_never_reaches_another_root(self):
        (self.job / "bn-e2e-link").symlink_to(self.foreign, target_is_directory=True)
        r = self.sweep(self.job)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertFalse(self.calls.exists())


class GitNoreplyTests(ScriptTest):
    # The logic is tested in Rust (wt/noreply.rs); with a binary that predates `wt noreply`, these
    # cover the shim's fallback to the shell version.
    def setUp(self):
        super().setUp()
        self.fake("workspan", "#!/bin/sh\nexit 2\n")

    def test_commits_carry_the_noreply_address_and_check_passes(self):
        work = self.repo()
        r = self.run_([str(BIN / "git-noreply"), "commit", "-q", "--allow-empty", "-m", "x"], cwd=work,
                      GIT_AUTHOR_EMAIL="private@example.com")
        self.assertEqual(r.returncode, 0, r.stderr)
        emails = subprocess.run(["git", "log", "-1", "--format=%ae %ce"], cwd=work,
                                capture_output=True, text=True).stdout.split()
        self.assertEqual(emails, [NOREPLY, NOREPLY])
        self.assertEqual(self.run_([str(BIN / "git-noreply"), "check"], cwd=work).returncode, 0)

    def test_check_names_a_bad_commit_without_its_address(self):
        work = self.repo()
        subprocess.run(["git", "-c", "user.email=private@example.com", "commit", "-q",
                        "--allow-empty", "-m", "bad"], cwd=work, env=self.env, check=True)
        r = self.run_([str(BIN / "git-noreply"), "check"], cwd=work)
        self.assertEqual(r.returncode, 1)
        self.assertNotIn("private@example.com", r.stdout + r.stderr)

    def test_a_foreign_author_is_refused(self):
        work = self.repo()
        r = self.run_([str(BIN / "git-noreply"), "commit", "--allow-empty", "-m", "x",
                       "--author=A <a@b.c>"], cwd=work)
        self.assertEqual(r.returncode, 1)
        self.assertIn("refusing --author", r.stderr)


class StowCheckTests(ScriptTest):
    def setUp(self):
        super().setUp()
        self.fake("entire", "#!/bin/sh\necho 'capturing to private remote'\n")

    def test_a_clean_pushed_worktree_is_safe(self):
        work = self.repo(github=False)
        self.git("push", "-q", "-u", "origin", "feat", cwd=work)
        r = self.run_(["sh", str(BIN / "stow-check.sh")], cwd=work)
        self.assertEqual(r.returncode, 0, r.stdout)
        self.assertIn("plan: step 2/3 write it", r.stdout)

    def test_dirty_unpushed_or_uncaptured_blocks(self):
        work = self.repo(github=False)
        self.git("commit", "-q", "--allow-empty", "-m", "local", cwd=work)
        (work / "f").write_text("x")
        self.fake("entire", "#!/bin/sh\necho 'not set up'\n")
        r = self.run_(["sh", str(BIN / "stow-check.sh")], cwd=work)
        self.assertEqual(r.returncode, 1)
        blocks = [l for l in r.stdout.splitlines() if l.startswith("block")]
        self.assertEqual(len(blocks), 3, r.stdout)


class FinishTests(ScriptTest):
    def setUp(self):
        super().setUp()
        # finish.sh calls its sibling draft-pr.sh; give it a fake one beside a copy.
        self.scripts = self.root / "scripts"
        self.scripts.mkdir()
        shutil.copy(BIN / "finish.sh", self.scripts / "finish.sh")
        shutil.copy(BIN / "finish-legacy.sh", self.scripts / "finish-legacy.sh")
        # The logic is tested in Rust (cmd/agent_finish.rs); with a binary that predates
        # `agent finish`, these cover the shim's fallback to the shell version.
        self.fake("workspan", '#!/bin/sh\ncase "$1 $2" in "agent finish") exit 2 ;; esac\n'
                  'printf \'%s\\n\' "$*" >> "$CALLS"\n')
        (self.scripts / "draft-pr.sh").write_text(
            "#!/bin/sh\necho 'draft-pr: https://github.com/x/y/pull/9'\n")
        (self.scripts / "draft-pr.sh").chmod(0o755)
        self.finish = str(self.scripts / "finish.sh")

    def test_uncommitted_work_is_refused(self):
        work = self.repo(github=False)
        (work / "f").write_text("x")
        r = self.run_(["bash", self.finish, "attn", "a1", "done"], cwd=work)
        self.assertEqual(r.returncode, 1)
        self.assertIn("uncommitted", r.stderr)

    def test_attn_without_commits_reports_notes_only(self):
        work = self.repo(github=False)
        r = self.run_(["bash", self.finish, "attn", "a1", "looked, nothing to change"], cwd=work)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.calls.read_text().strip(), "attn done a1 --notes looked, nothing to change")

    def test_agent_with_commits_reports_the_pr(self):
        work = self.repo(github=False)
        self.git("commit", "-q", "--allow-empty", "-m", "feat: x", cwd=work)
        r = self.run_(["bash", self.finish, "agent", "did x"], cwd=work)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("agent done --summary did x --pr https://github.com/x/y/pull/9",
                      self.calls.read_text())

    def test_agent_without_commits_is_refused(self):
        work = self.repo(github=False)
        r = self.run_(["bash", self.finish, "agent", "nothing"], cwd=work)
        self.assertEqual(r.returncode, 1)
        self.assertIn("report-only", r.stderr)


class SmallScriptTests(ScriptTest):
    def test_orient_finds_the_governing_task_from_discover(self):
        work = self.repo(github=False)
        (self.root / "t7.md").write_text("# task seven context\n")
        r = self.run_(["sh", str(BIN / "orient.sh"), "focus"], cwd=work)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("== task context (t7) ==", r.stdout)
        self.assertIn("# task seven context", r.stdout)
        self.assertIn("discover focus", self.calls.read_text())

    def test_codespace_diff_rejects_a_hostile_base(self):
        r = self.run_(["sh", str(BIN / "tmux-codespace-diff.sh"), "--base", "x;rm -rf /", "%1"])
        self.assertEqual(r.returncode, 2)

    def test_tmux_bang_without_tmux_hands_the_command_back(self):
        r = self.run_(["sh", str(BIN / "tmux-bang.sh"), "--no-confirm", "--cwd", "/tmp", "true"])
        self.assertEqual(r.returncode, 2)
        self.assertIn("! true", r.stderr)

    def test_machine_upgrade_without_hosts_stops(self):
        r = self.run_(["sh", str(JOBS / "machine-upgrade.sh")], cwd=self.repo(github=False))
        self.assertEqual(r.returncode, 2)
        self.assertIn("no tunnel hosts", r.stderr)


class PrPacketTests(ScriptTest):
    def test_github_packet_names_the_base_and_diffs_against_it(self):
        work = self.repo()
        self.fake("gh", '#!/bin/sh\necho \'{"title":"T","body":"B","baseRefName":"main"}\'\n')
        r = self.run_(["sh", str(BIN / "pr-packet.sh"), "5", "GitHub"], cwd=work)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("title: T\nbase:  main", r.stdout)
        self.assertIn("--- origin/main...HEAD", r.stdout)

    def test_ado_base_drops_refs_heads(self):
        work = self.repo(github=False)
        self.fake("az", '#!/bin/sh\necho \'{"title":"T","description":"D","targetRefName":"refs/heads/develop"}\'\n')
        r = self.run_(["sh", str(BIN / "pr-packet.sh"), "5", "Azure DevOps"], cwd=work)
        self.assertIn("base:  develop", r.stdout)

    def test_an_unknown_origin_is_refused(self):
        r = self.run_(["sh", str(BIN / "pr-packet.sh"), "5"], cwd=self.repo(github=False))
        self.assertEqual(r.returncode, 2)


class GuardGitTests(ScriptTest):
    # The rules are tested in Rust (cmd/hook/guard_tests.rs). Here the binary is one that predates
    # `hook` (clap exits 2), so these cover the shim's fallback to the shell guard.
    def setUp(self):
        super().setUp()
        self.fake("workspan", "#!/bin/sh\nexit 2\n")

    def decide(self, command):
        payload = '{"tool_name":"Bash","tool_input":{"command":%s}}' % __import__("json").dumps(command)
        r = subprocess.run(["bash", str(BIN / "guard-git.sh")], input=payload, env=self.env,
                           capture_output=True, text=True, timeout=30)
        return "deny" in r.stdout

    def test_tree_wide_discard_and_staging_are_denied(self):
        for c in ["git checkout .", "git checkout -- .", "git restore .", "git add -A",
                  "git add .", "git add --all && git commit -m x", "git -C /w restore ."]:
            self.assertTrue(self.decide(c), c)

    def test_targeted_forms_pass(self):
        for c in ["git add src/a.rs", "git add -A crates config", "git checkout main",
                  "git checkout -- src/a.rs", "git restore --staged .", "git add ./src",
                  "git status && git diff ."]:
            self.assertFalse(self.decide(c), c)


if __name__ == "__main__":
    unittest.main()
