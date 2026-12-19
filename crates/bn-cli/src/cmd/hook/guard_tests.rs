use super::super::{guard_answer, payload_command};
use super::decide;
use serde_json::json;

const DENY: &[&str] = &[
    // force-push, in every spelling
    "git push --force origin main",
    "git push -f",
    "git push origin +main",
    "git push --force-with-lease",
    "git push -uf origin x",
    "git push -fu",
    "(git push -f)",
    "echo $(git push -f)",
    "/usr/bin/git push --force",
    "sh -c 'git push --force'",
    "x & git push -f",
    "git push --mirror",
    // remote branch deletes
    "git push origin --delete x",
    "git push origin :x",
    "git push -d origin x",
    // history and tree destruction
    "git reset --hard HEAD~1",
    "git -C /x reset --hard",
    "git --git-dir .git push -f",
    "git --work-tree . reset --hard",
    "git -c a=b --namespace n push --force",
    "git --attr-source HEAD push -f",
    "git --some-future-option x reset --hard",
    "git branch -D foo",
    "git branch -d -f x",
    "git branch --delete --force x",
    "git branch -Df x",
    "git clean -fd",
    "git clean -Xdf",
    "git clean --force",
    "git checkout .",
    "git checkout -- .",
    "git checkout HEAD -- .",
    "git checkout -f main",
    "git restore .",
    "git -C /w restore .",
    "git restore --staged --worktree .",
    // the stash is shared across worktrees
    "git stash",
    "git stash pop",
    "cd x && git stash",
    "git stash -u",
    "git stash push -u",
    // staging everything
    "git add -A",
    "git add .",
    "git add --all && git commit -m x",
    "git add -A .",
    "git add -v .",
    // tmux sessions must be named: an unnamed one gets a number instead of its repo
    "tmux",
    "tmux new -d",
    "tmux new-session -d -c /tmp",
    "tmux -L x new-session -d",
    "env -u TMUX tmux new-session -d",
    "cd x && tmux new -d",
    "bash -c \"tmux new-session -d\"",
    "id=$(tmux new-session -d -P)",
    "tmux kill-server; tmux new-session -d",
    "sh -c 'tmux new -d'",
    "bash -lc \"cd x && tmux new -d\"",
    "zsh -c 'tmux'",
];

const ALLOW: &[&str] = &[
    "git push origin feature",
    "git push --set-upstream origin x",
    "git push -u origin feat",
    "git push --follow-tags",
    "git push --dry-run origin x",
    "git push git@github.com:a/b.git main",
    "git push origin HEAD:refs/heads/x",
    "git -C /x push origin feat",
    "git --no-pager log --oneline",
    "git --unknown-flag status",
    "git commit -m \"never git push -f here\"",
    "git reset --soft HEAD~1",
    "git branch -d foo",
    "git branch -f x origin/main",
    "git clean -n",
    "git checkout main",
    "git checkout -b feat",
    "git checkout -- src/a.rs",
    "git restore --staged .",
    "git stash list",
    "git stash show -p",
    "git stash apply abc123",
    "git stash push -u -m tag",
    "git stash push -m \"wip x\"",
    "git add src/a.rs",
    "git add -A crates config",
    "git add ./src",
    "git add -u",
    "git fetch origin main:main",
    "git status",
    "git status && git diff",
    "git status && git diff .",
    "ls -la",
    "make 2>&1 | tail",
    "tmux new-session -d -s workspan",
    "tmux new -A -s main",
    "tmux new -ds repo",
    "tmux new-session -d -c \"/x y\" -s repo",
    "tmux -L x new-session -d -s t",
    "tmux ls",
    "tmux -V",
    "echo \"$(tmux -V)\"",
    "tmux new-window -d -t workspan: -n build",
    "which tmux",
    "grep tmux file",
    "ls ~/.bin/tmux/",
    "tmux has-session -t x || tmux new-session -d -s x",
    "echo \"tmux new -d\"",
    "jq -n --arg c \"tmux new -d\" '{}'",
    "git commit -m 'fix: tmux new -d; tmux'",
    "echo 'a; tmux new -d' && ls",
    "printf '%s' \"x | tmux\"",
    "grep -n \"\\\"tmux new\\\"\" f",
];

fn claude(c: &str) -> serde_json::Value {
    json!({"tool_name": "Bash", "tool_input": {"command": c}})
}

fn copilot(c: &str) -> serde_json::Value {
    json!({"toolName": "bash", "toolArgs": json!({"command": c}).to_string()})
}

#[test]
fn every_deny_case_is_denied_in_both_payload_shapes() {
    for c in DENY {
        assert!(decide(c).is_some(), "expected deny: {c}");
        let a = guard_answer(&claude(c)).expect(c);
        assert_eq!(a["hookSpecificOutput"]["permissionDecision"], "deny", "{c}");
        let a = guard_answer(&copilot(c)).expect(c);
        assert_eq!(a["permissionDecision"], "deny", "{c}");
    }
}

#[test]
fn every_allow_case_is_allowed_in_both_payload_shapes() {
    for c in ALLOW {
        assert_eq!(decide(c), None, "expected allow: {c}");
        assert!(guard_answer(&claude(c)).is_none(), "{c}");
        assert!(guard_answer(&copilot(c)).is_none(), "{c}");
    }
}

#[test]
fn copilot_tool_args_may_be_an_object() {
    let p = json!({"toolName": "bash", "toolArgs": {"command": "git push -f"}});
    assert_eq!(payload_command(&p).as_deref(), Some("git push -f"));
}

#[test]
fn a_tool_without_a_command_is_allowed() {
    let p = json!({"tool_name": "Read", "tool_input": {"file_path": "x"}});
    assert!(guard_answer(&p).is_none());
    assert!(guard_answer(&json!({"toolName": "view", "toolArgs": "{}"})).is_none());
}

#[test]
fn an_unreadable_shell_command_is_never_an_allow() {
    let claude = json!({"tool_name": "Bash", "tool_input": {"command": null}});
    let copilot = json!({"toolName": "bash", "toolArgs": "{"});
    assert_eq!(
        guard_answer(&claude).unwrap()["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert_eq!(
        guard_answer(&copilot).unwrap()["permissionDecision"],
        "deny"
    );
    let unknown = guard_answer(&serde_json::Value::Null).unwrap();
    assert_eq!(unknown["permissionDecision"], "deny");
    assert_eq!(unknown["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn a_large_heredoc_stays_fast() {
    let body = "line of text with 'quotes' and \"more\" ; | && \n".repeat(25_000);
    let cmd = format!("cat <<'EOF' > f\n{body}EOF");
    let t = std::time::Instant::now();
    assert_eq!(decide(&cmd), None);
    assert!(
        t.elapsed() < std::time::Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn literal_heredocs_are_data_but_following_commands_and_expansions_are_guarded() {
    for command in [
        "cat <<'EOF'\ngit push -f\nEOF\n",
        "cat <<-\"EOF\"\n\tgit push -f\n\tEOF\n",
        "cat <<'FIRST' <<'SECOND'\ngit push -f\nFIRST\ngit reset --hard\nSECOND\n",
    ] {
        assert_eq!(decide(command), None, "{command}");
        assert_eq!(
            decide(&format!("{command}git push -f")),
            Some("force-push"),
            "{command}"
        );
    }
    for command in [
        "cat <<EOF\n$(git push -f)\nEOF",
        "cat <<'EOF'suffix\n$(git push -f)\nEOFsuffix",
        "cat <<RAW <<'LITERAL'\n$(git push -f)\nRAW\ndata\nLITERAL",
        "cat <<RAW\ncat <<'NESTED'\n$(git push -f)\nNESTED\nRAW",
        "echo ok # <<'EOF'\ngit push -f\nEOF",
    ] {
        assert_eq!(decide(command), Some("force-push"), "{command}");
    }
}

#[test]
fn multibyte_text_before_a_quote_does_not_panic() {
    let cmd = format!("echo {} 'x'", "é".repeat(40));
    assert_eq!(decide(&cmd), None);
}
