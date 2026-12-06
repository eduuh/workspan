//! `workspan repos` — the repo fleet as one addressable thing (see [`crate::cli::ReposCmd`]).
//!
//! Two facts about the bare+worktree layout shape this command. First, the inventory already
//! exists: `<bare_dir>/<name>.git` is the only source that knows about a repo you cloned but have
//! taken no note on. Second, every managed clone keeps a worktree on its default branch at
//! `<worktree_dir>/<repo>/<default>`, so `foreach` has a real working copy to run in by default —
//! but the warm pool slots beside it (`_pool/N`) are checked out DETACHED, so finding that
//! worktree means matching `branch refs/heads/<default>` in the porcelain, not picking an entry
//! out of `worktree list`. A repo whose default worktree is missing falls back to the bare dir,
//! where plumbing (`fetch`, `log`, `for-each-ref`) still works.
use crate::*;
use std::path::{Path, PathBuf};
use std::process::Command;

const RED: &str = style::Tone::Danger.sgr();
const GREEN: &str = style::Tone::Ok.sgr();
const YELLOW: &str = style::Tone::Warn.sgr();
const NC: &str = style::RESET;

/// One repo's result from a `foreach` pass.
struct RunResult {
    repo: String,
    dir: PathBuf,
    /// `None` when the repo was skipped (no worktree on the requested branch).
    exit: Option<i32>,
    stdout: String,
    stderr: String,
}

impl RunResult {
    fn ok(&self) -> bool {
        self.exit == Some(0)
    }

    fn skipped(&self) -> bool {
        self.exit.is_none()
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "repo": self.repo,
            "dir": self.dir.to_string_lossy(),
            "exit": self.exit,
            "ok": self.ok(),
            "skipped": self.skipped(),
            "stdout": self.stdout,
            "stderr": self.stderr,
        })
    }
}

pub(crate) fn emit_repos(cfg: &Config, action: Option<ReposCmd>, json: bool) -> i32 {
    match action.unwrap_or(ReposCmd::List) {
        ReposCmd::List => list(cfg, json),
        ReposCmd::Status { all, repo } => status(cfg, &repo, all, json),
        ReposCmd::Grep {
            pattern,
            ignore_case,
            repo,
            pick,
        } => grep(cfg, &pattern, ignore_case, &repo, pick, json),
        ReposCmd::Foreach {
            worktree,
            bare,
            repo,
            jobs,
            argv,
        } => {
            let target = match (bare, worktree.as_deref()) {
                (true, _) => Target::Bare,
                (false, Some(b)) => Target::Branch(b),
                (false, None) => Target::Default,
            };
            foreach(cfg, &target, &repo, jobs, &argv, json)
        }
    }
}

/// Every cloned repo as `(name, bare dir)`, in name order.
fn fleet(cfg: &Config) -> Vec<(String, PathBuf)> {
    bn_core::repos::inventory(cfg)
        .into_iter()
        .map(|r| (r.repo, r.git_dir))
        .collect()
}

/// `git -C <dir> <args>` → trimmed stdout, or `None` when git failed.
fn git_in(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The worktrees git has registered for `bare`, as `(path, checked-out branch)`. Detached
/// checkouts (every warm pool slot) have no branch and are left out — `--worktree` selects by
/// branch name, so a slot that is on no branch can never be the target.
fn worktrees_of(bare: &Path) -> Vec<(PathBuf, String)> {
    crate::wt::worktree_rows(bare)
        .into_iter()
        .filter_map(|r| r.branch.map(|b| (r.path, b)))
        .collect()
}

fn list(cfg: &Config, json: bool) -> i32 {
    let repos = bn_core::repos::inventory(cfg);
    if repos.is_empty() {
        let (bare_dir, _) = crate::wt::layout(cfg);
        if json {
            json_ok(
                "repos",
                serde_json::json!({ "dir": bare_dir.to_string_lossy(), "repos": [] }),
            );
        } else {
            println!("No cloned repos under {}.", bare_dir.display());
        }
        return 0;
    }
    let rows: Vec<serde_json::Value> = repos
        .iter()
        .map(|r| {
            let (bare, head) = (&r.git_dir, &r.default_branch);
            let branches = git_in(bare, &["for-each-ref", "--format=%(refname)", "refs/heads"])
                .map(|s| s.lines().count())
                .unwrap_or(0);
            let worktrees = worktrees_of(bare).len();
            let last = git_in(bare, &["log", "-1", "--format=%cr", head]).unwrap_or_default();
            serde_json::json!({
                "repo": r.repo,
                "git_dir": bare.to_string_lossy(),
                "default_branch": head,
                "remote": r.remote,
                "branches": branches,
                "worktrees": worktrees,
                "last_commit": last,
            })
        })
        .collect();
    if json {
        let (bare_dir, _) = crate::wt::layout(cfg);
        json_ok(
            "repos",
            serde_json::json!({ "dir": bare_dir.to_string_lossy(), "repos": rows }),
        );
        return 0;
    }
    println!("{:<24} {:<14} {:>8} {:>4}  LAST COMMIT", "REPO", "DEFAULT", "BRANCHES", "WT");
    for row in &rows {
        println!(
            "{:<24} {:<14} {:>8} {:>4}  {}",
            row["repo"].as_str().unwrap_or(""),
            row["default_branch"].as_str().unwrap_or("-"),
            row["branches"].as_u64().unwrap_or(0),
            row["worktrees"].as_u64().unwrap_or(0),
            row["last_commit"].as_str().unwrap_or(""),
        );
    }
    0
}

/// One branch worktree's local git state, as `repos status` reports it.
#[derive(Debug, Default, PartialEq, Eq)]
struct WtState {
    repo: String,
    branch: String,
    path: PathBuf,
    /// Lines of `git status --porcelain`.
    dirty: usize,
    /// Commits ahead of the upstream; `None` when the branch tracks nothing.
    unpushed: Option<usize>,
    /// Commits not on the default branch's remote ref — the work an untracked branch would lose.
    local_only: usize,
    /// Commits on the default branch's remote ref that this branch lacks.
    behind_default: usize,
    /// The ref `behind_default` and `local_only` were measured against, e.g. `origin/main`.
    base: String,
}

impl WtState {
    /// Something here would be lost or left behind if the worktree vanished.
    fn needs_attention(&self) -> bool {
        self.dirty > 0
            || self.unpushed.is_some_and(|n| n > 0)
            || (self.unpushed.is_none() && self.local_only > 0)
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "repo": self.repo,
            "branch": self.branch,
            "path": self.path.to_string_lossy(),
            "dirty": self.dirty,
            "upstream": self.unpushed.is_some(),
            "unpushed": self.unpushed.unwrap_or(self.local_only),
            "behind_default": self.behind_default,
            "base": self.base,
            "attention": self.needs_attention(),
        })
    }
}

fn count(dir: &Path, args: &[&str]) -> usize {
    git_in(dir, args)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Read one worktree's state. `base` is the ref "behind" and "local-only" are measured against.
fn wt_state(repo: &str, branch: &str, path: &Path, base: &str) -> WtState {
    let dirty = git_in(path, &["--no-optional-locks", "status", "--porcelain"])
        .map(|s| s.lines().filter(|l| !l.is_empty()).count())
        .unwrap_or(0);
    let unpushed = git_in(path, &["rev-parse", "--abbrev-ref", "@{upstream}"])
        .map(|_| count(path, &["rev-list", "--count", "@{upstream}..HEAD"]));
    WtState {
        repo: repo.to_string(),
        branch: branch.to_string(),
        path: path.to_path_buf(),
        dirty,
        unpushed,
        local_only: count(path, &["rev-list", "--count", &format!("{base}..HEAD")]),
        behind_default: count(path, &["rev-list", "--count", &format!("HEAD..{base}")]),
        base: base.trim_start_matches("refs/remotes/").to_string(),
    }
}

/// Every branch worktree of one repo. Detached checkouts (idle pool slots) hold no branch work.
fn repo_states(name: &str, bare: &Path) -> Vec<WtState> {
    let default = git_in(bare, &["symbolic-ref", "--short", "HEAD"]).unwrap_or_default();
    let remote_ref = format!("refs/remotes/origin/{default}");
    let base = if git_in(bare, &["rev-parse", "--verify", "--quiet", &remote_ref]).is_some() {
        remote_ref
    } else {
        default
    };
    worktrees_of(bare)
        .into_iter()
        .filter(|(path, _)| path.is_dir())
        .map(|(path, branch)| wt_state(name, &branch, &path, &base))
        .collect()
}

fn status(cfg: &Config, only: &[String], all: bool, json: bool) -> i32 {
    let repos = select(fleet(cfg), only);
    let mut states: Vec<WtState> = std::thread::scope(|scope| {
        // Spawn every repo before joining any; a lazy iterator would run them one at a time.
        #[allow(clippy::needless_collect)]
        let handles: Vec<_> = repos
            .iter()
            .map(|(name, bare)| scope.spawn(move || repo_states(name, bare)))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .flatten()
            .collect()
    });
    states.sort_by(|a, b| (&a.repo, &a.branch).cmp(&(&b.repo, &b.branch)));
    let total = states.len();
    let shown: Vec<&WtState> = states
        .iter()
        .filter(|s| all || s.needs_attention())
        .collect();
    let attention = states.iter().filter(|s| s.needs_attention()).count();

    if json {
        json_ok(
            "repos-status",
            serde_json::json!({
                "worktrees": shown.iter().map(|s| s.to_json()).collect::<Vec<_>>(),
                "attention": attention,
                "total": total,
            }),
        );
        return 0;
    }
    for s in &shown {
        cprintln!("{}", status_line(s));
    }
    if shown.is_empty() {
        println!("Nothing uncommitted or unpushed across {total} worktrees.");
    } else {
        println!("\n{attention} of {total} worktrees need attention");
    }
    0
}

fn status_line(s: &WtState) -> String {
    let mut parts = Vec::new();
    if s.dirty > 0 {
        parts.push(format!("{RED}{} uncommitted{NC}", s.dirty));
    }
    match s.unpushed {
        Some(n) if n > 0 => parts.push(format!("{YELLOW}{n} unpushed{NC}")),
        None if s.local_only > 0 => {
            parts.push(format!("{YELLOW}{} local-only, no upstream{NC}", s.local_only));
        }
        _ => {}
    }
    if s.behind_default > 0 {
        parts.push(format!("{} behind {}", s.behind_default, s.base));
    }
    if parts.is_empty() {
        parts.push(format!("{GREEN}clean{NC}"));
    }
    format!("{}/{}  {}", s.repo, s.branch, parts.join(" · "))
}

/// One `git grep` hit.
#[derive(Debug, PartialEq, Eq)]
struct Hit {
    repo: String,
    /// Path relative to the repo root.
    path: String,
    line: usize,
    text: String,
    /// The file on disk; `None` when the repo was searched through its bare git dir.
    file: Option<PathBuf>,
}

/// Parse `git grep -n -z` output: `path\0line\0text` per line. A bare-dir search prefixes each
/// path with the searched tree (`HEAD:`), which is stripped.
fn parse_grep(repo: &str, root: Option<&Path>, out: &str) -> Vec<Hit> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\0');
            let path = f.next()?;
            let line = f.next()?.parse().ok()?;
            let text = f.next()?.trim().to_string();
            let path = match root {
                Some(_) => path,
                None => path.strip_prefix("HEAD:").unwrap_or(path),
            }
            .to_string();
            Some(Hit {
                repo: repo.to_string(),
                file: root.map(|r| r.join(&path)),
                path,
                line,
                text,
            })
        })
        .collect()
}

fn grep_repo(name: &str, bare: &Path, pattern: &str, ignore_case: bool) -> Vec<Hit> {
    let Some(dir) = target_dir(bare, &Target::Default) else {
        return Vec::new();
    };
    let in_bare = dir == bare;
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&dir).args(["grep", "-n", "-z", "-I", "--no-color"]);
    if ignore_case {
        cmd.arg("-i");
    }
    cmd.arg("-e").arg(pattern);
    if in_bare {
        cmd.arg("HEAD");
    }
    // Exit 1 is "no match"; anything else unreadable is treated the same — no hits.
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    let root = (!in_bare).then_some(dir.as_path());
    parse_grep(name, root, &String::from_utf8_lossy(&out.stdout))
}

fn grep(
    cfg: &Config,
    pattern: &str,
    ignore_case: bool,
    only: &[String],
    pick: bool,
    json: bool,
) -> i32 {
    let repos = select(fleet(cfg), only);
    let hits: Vec<Hit> = std::thread::scope(|scope| {
        // Spawn every repo before joining any; a lazy iterator would run them one at a time.
        #[allow(clippy::needless_collect)]
        let handles: Vec<_> = repos
            .iter()
            .map(|(name, bare)| scope.spawn(move || grep_repo(name, bare, pattern, ignore_case)))
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .flatten()
            .collect()
    });
    if json {
        let rows: Vec<serde_json::Value> = hits
            .iter()
            .map(|h| {
                serde_json::json!({
                    "repo": h.repo,
                    "path": h.path,
                    "line": h.line,
                    "text": h.text,
                    "file": h.file.as_ref().map(|f| f.to_string_lossy()),
                })
            })
            .collect();
        json_ok(
            "repos-grep",
            serde_json::json!({ "hits": rows, "repos": repos.len() }),
        );
        return i32::from(hits.is_empty());
    }
    if hits.is_empty() {
        eprintln!("No matches in {} repos.", repos.len());
        return 1;
    }
    if pick {
        return pick_hit(&hits);
    }
    for h in &hits {
        cprintln!(
            "{GREEN}{}/{}{NC}:{YELLOW}{}{NC}: {}",
            h.repo,
            h.path,
            h.line,
            h.text
        );
    }
    0
}

/// fzf over the hits (preview highlights the line), then `$EDITOR +line file` on the choice.
fn pick_hit(hits: &[Hit]) -> i32 {
    use std::io::Write;
    use std::process::Stdio;
    // Tab-separated: index, file, line, display. Only the index is read back; file and line come
    // from the hit itself, so matched text (which a repo controls) can never become an argument.
    // Display goes last with tabs/newlines flattened, so it cannot shift the preview's columns.
    let rows: Vec<String> = hits
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let file = h
                .file
                .as_ref()
                .map(|f| f.to_string_lossy().replace(['\t', '\n'], " "))
                .unwrap_or_default();
            let shown = format!("{}/{}:{}: {}", h.repo, h.path, h.line, h.text)
                .replace(['\t', '\n', '\r'], " ");
            format!("{i}\t{file}\t{}\t{shown}", h.line)
        })
        .collect();
    let Ok(mut child) = Command::new("fzf")
        .args([
            "--reverse",
            "--delimiter",
            "\t",
            "--with-nth",
            "4",
            "--header",
            "workspan repos grep · enter opens in $EDITOR, esc cancels",
            "--preview",
            "bat --style=numbers --color=always --highlight-line {3} {2} 2>/dev/null \
             || cat -n {2}",
            "--preview-window",
            "right,55%,+{3}-/2",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    else {
        eprintln!("fzf is not installed; run without --pick.");
        return 1;
    };
    let input = rows.join("\n");
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let Ok(out) = child.wait_with_output() else {
        return 1;
    };
    let row = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    let Some(hit) = row
        .split('\t')
        .next()
        .and_then(|i| i.parse::<usize>().ok())
        .and_then(|i| hits.get(i))
    else {
        return 0; // cancelled
    };
    let Some(file) = &hit.file else {
        println!(
            "{}/{}:{}  (no worktree to open; searched the bare clone)",
            hit.repo, hit.path, hit.line
        );
        return 0;
    };
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nvim".to_string());
    let status = Command::new(&editor)
        .arg(format!("+{}", hit.line))
        .arg("--")
        .arg(file)
        .status();
    i32::from(!status.is_ok_and(|s| s.success()))
}

/// Which directory a `foreach` pass runs in for one repo.
///
/// `Bare` is the git dir. `Branch` is the worktree checked out on that branch, and answers `None`
/// when the repo has none — the caller reports that as skipped, not failed. `Default` resolves the
/// repo's own default branch and falls back to the bare dir, so a repo that has lost its main
/// worktree still answers plumbing instead of dropping out of the fan-out.
enum Target<'a> {
    Bare,
    Default,
    Branch(&'a str),
}

fn target_dir(bare: &Path, target: &Target) -> Option<PathBuf> {
    let want = match target {
        Target::Bare => return Some(bare.to_path_buf()),
        Target::Branch(b) => (*b).to_string(),
        Target::Default => git_in(bare, &["symbolic-ref", "--short", "HEAD"])?,
    };
    let found = worktrees_of(bare)
        .into_iter()
        .find(|(path, b)| *b == want && path.is_dir())
        .map(|(path, _)| path);
    match target {
        Target::Default => found.or_else(|| Some(bare.to_path_buf())),
        _ => found,
    }
}

fn run_one(name: &str, bare: &Path, target: &Target, argv: &[String]) -> RunResult {
    let Some(dir) = target_dir(bare, target) else {
        return RunResult {
            repo: name.to_string(),
            dir: bare.to_path_buf(),
            exit: None,
            stdout: String::new(),
            stderr: String::new(),
        };
    };
    // `argv` is `required = true`, so clap has already rejected the empty case.
    let Some((program, rest)) = argv.split_first() else {
        return RunResult {
            repo: name.to_string(),
            dir,
            exit: Some(1),
            stdout: String::new(),
            stderr: "no command given".to_string(),
        };
    };
    let out = Command::new(program).args(rest).current_dir(&dir).output();
    match out {
        Ok(out) => RunResult {
            repo: name.to_string(),
            dir,
            // A signal-killed child reports no code; call that a failure rather than a success.
            exit: Some(out.status.code().unwrap_or(1)),
            stdout: String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim_end().to_string(),
        },
        Err(e) => RunResult {
            repo: name.to_string(),
            dir,
            exit: Some(127),
            stdout: String::new(),
            stderr: format!("{program}: {e}"),
        },
    }
}

/// Narrow the fleet to `wanted` (case-insensitive, `.git`-tolerant). An empty filter keeps all.
fn select(repos: Vec<(String, PathBuf)>, wanted: &[String]) -> Vec<(String, PathBuf)> {
    if wanted.is_empty() {
        return repos;
    }
    let wanted: Vec<String> = wanted
        .iter()
        .map(|w| w.trim_end_matches(".git").to_lowercase())
        .collect();
    repos
        .into_iter()
        .filter(|(name, _)| wanted.contains(&name.to_lowercase()))
        .collect()
}

fn foreach(
    cfg: &Config,
    target: &Target,
    only: &[String],
    jobs: usize,
    argv: &[String],
    json: bool,
) -> i32 {
    let repos = select(fleet(cfg), only);
    if repos.is_empty() {
        fail_json(
            json,
            "repos-foreach",
            "no_repos",
            "No repos matched. `workspan repos list` shows the fleet.",
        );
    }
    // Hand each worker a contiguous slice of the fleet. `jobs` is clamped to at least one so
    // `--jobs 0` degrades to serial instead of dividing by zero.
    let jobs = jobs.max(1).min(repos.len());
    let chunk = repos.len().div_ceil(jobs);
    let mut results: Vec<RunResult> = std::thread::scope(|scope| {
        // Every worker is spawned before any is joined — collecting the handles lazily would
        // run the chunks one after another and make `--jobs` a no-op.
        let mut handles = Vec::with_capacity(jobs);
        for slice in repos.chunks(chunk) {
            handles.push(scope.spawn(move || {
                slice
                    .iter()
                    .map(|(name, bare)| run_one(name, bare, target, argv))
                    .collect::<Vec<_>>()
            }));
        }
        let mut out = Vec::with_capacity(repos.len());
        for handle in handles {
            if let Ok(chunk) = handle.join() {
                out.extend(chunk);
            }
        }
        out
    });
    results.sort_by(|a, b| a.repo.cmp(&b.repo));

    let failed = results.iter().filter(|r| !r.ok() && !r.skipped()).count();
    if json {
        let rows: Vec<serde_json::Value> = results.iter().map(RunResult::to_json).collect();
        json_ok(
            "repos-foreach",
            serde_json::json!({
                "repos": rows,
                "failed": failed,
                "skipped": results.iter().filter(|r| r.skipped()).count(),
            }),
        );
    } else {
        for r in &results {
            render_one(r, target);
        }
        println!(
            "\n{}/{} ok, {failed} failed",
            results.len() - failed - results.iter().filter(|r| r.skipped()).count(),
            results.len()
        );
    }
    i32::from(failed > 0)
}

/// One repo's human-readable block: a header line, then whatever the command said.
fn render_one(r: &RunResult, target: &Target) {
    if r.skipped() {
        let want = match target {
            Target::Branch(b) => *b,
            _ => "the requested branch",
        };
        cprintln!("{YELLOW}{} — skipped (no worktree on {want}){NC}", r.repo);
        return;
    }
    let exit = r.exit.unwrap_or(1);
    if r.ok() {
        cprintln!("{GREEN}{}{NC}", r.repo);
    } else {
        cprintln!("{RED}{} — exit {exit}{NC}", r.repo);
    }
    for line in r.stdout.lines().chain(r.stderr.lines()) {
        println!("  {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_grep, select, WtState};
    use std::path::Path;
    use std::path::PathBuf;

    fn fleet() -> Vec<(String, PathBuf)> {
        ["atlas", "bn", "wira360"]
            .iter()
            .map(|n| ((*n).to_string(), PathBuf::from(format!("/p/bare/{n}.git"))))
            .collect()
    }

    #[test]
    fn an_empty_filter_keeps_the_whole_fleet() {
        assert_eq!(select(fleet(), &[]).len(), 3);
    }

    #[test]
    fn names_are_matched_case_insensitively_and_tolerate_a_git_suffix() {
        let picked = select(fleet(), &["BN".to_string(), "wira360.git".to_string()]);
        let names: Vec<&str> = picked.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["bn", "wira360"]);
    }

    #[test]
    fn a_name_that_matches_nothing_selects_nothing() {
        assert!(select(fleet(), &["nope".to_string()]).is_empty());
    }

    fn wt(dirty: usize, unpushed: Option<usize>, local_only: usize) -> WtState {
        WtState {
            dirty,
            unpushed,
            local_only,
            ..WtState::default()
        }
    }

    #[test]
    fn a_clean_pushed_branch_needs_nothing_even_when_behind() {
        let s = WtState {
            behind_default: 12,
            ..wt(0, Some(0), 3)
        };
        assert!(!s.needs_attention());
    }

    #[test]
    fn uncommitted_or_unpushed_work_needs_attention() {
        assert!(wt(2, Some(0), 0).needs_attention());
        assert!(wt(0, Some(1), 1).needs_attention());
    }

    #[test]
    fn an_untracked_branch_counts_its_commits_off_the_default_branch() {
        assert!(wt(0, None, 4).needs_attention());
        assert!(!wt(0, None, 0).needs_attention());
    }

    #[test]
    fn grep_hits_resolve_to_files_in_the_worktree() {
        let out = "src/a.rs\x0012\x00    let x = foo();\nREADME.md\x003\x00foo: bar\n";
        let hits = parse_grep("bn", Some(Path::new("/w/bn/main")), out);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, "src/a.rs");
        assert_eq!(hits[0].line, 12);
        assert_eq!(hits[0].text, "let x = foo();");
        assert_eq!(hits[0].file.as_deref(), Some(Path::new("/w/bn/main/src/a.rs")));
    }

    #[test]
    fn a_bare_search_strips_the_tree_prefix_and_has_no_file() {
        let hits = parse_grep("bn", None, "HEAD:src/a.rs\x007\x00foo\n");
        assert_eq!(hits[0].path, "src/a.rs");
        assert_eq!(hits[0].file, None);
    }

    #[test]
    fn a_colon_in_the_matched_text_survives() {
        let hits = parse_grep("bn", None, "HEAD:a\x001\x00http://x:1\n");
        assert_eq!(hits[0].text, "http://x:1");
    }
}
