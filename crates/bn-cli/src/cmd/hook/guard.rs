//! `workspan hook guard-git`: deny destructive git commands, and unnamed tmux sessions, from
//! Claude (PreToolUse) and Copilot (preToolUse) before they run. Port of guard-git.sh.
//!
//! The command is reduced to code first: quoted text is data (a commit message naming a command
//! is not one), except the script of `sh -c '…'`, which is code. Then each segment — split on
//! `; && || | & $( ( )`, backticks and newlines — is judged on its own words.

/// The guard's verdict for one shell command: why it is denied, or `None` to allow it.
pub(crate) fn decide(cmd: &str) -> Option<&'static str> {
    let code = code_only(cmd);
    let segs = segments(&code);
    let words: Vec<Vec<&str>> = segs.iter().map(|s| s.split_whitespace().collect()).collect();
    let gits: Vec<(&str, &[&str])> = words.iter().flat_map(|w| git_calls(w)).collect();
    RULES
        .iter()
        .find(|(_, rule)| gits.iter().any(|(verb, args)| rule(verb, args)))
        .map(|(reason, _)| *reason)
        .or_else(|| {
            words
                .iter()
                .any(|w| unnamed_tmux_session(w))
                .then_some(TMUX_REASON)
        })
}

const TMUX_REASON: &str =
    "tmux session without -s (tmux would number it). Name it after the repo: tmux new-session -d -s <repo>";

type Rule = fn(&str, &[&str]) -> bool;

const RULES: &[(&str, Rule)] = &[
    ("force-push", |v, a| {
        v == "push"
            && a.iter().any(|w| {
                cluster_has(w, 'f')
                    || matches!(*w, "--force" | "--force-if-includes" | "--mirror")
                    || w.starts_with("--force-with-lease")
            })
    }),
    ("force-push (+refspec)", |v, a| {
        v == "push" && a.iter().any(|w| w.len() > 1 && w.starts_with('+'))
    }),
    ("deleting a remote branch", |v, a| {
        v == "push"
            && a.iter().any(|w| {
                cluster_has(w, 'd') || *w == "--delete" || (w.len() > 1 && w.starts_with(':'))
            })
    }),
    ("reset --hard", |v, a| {
        v == "reset" && a.iter().any(|w| w.starts_with("--hard"))
    }),
    ("branch -D", |v, a| {
        v == "branch"
            && (a.iter().any(|w| cluster_has(w, 'D'))
                || (a.iter().any(|w| cluster_has(w, 'd') || *w == "--delete")
                    && a.iter().any(|w| cluster_has(w, 'f') || *w == "--force")))
    }),
    ("clean -f", |v, a| {
        v == "clean" && a.iter().any(|w| cluster_has(w, 'f') || *w == "--force")
    }),
    ("bare git stash (shared across worktrees)", |v, a| {
        v == "stash" && bare_stash(a)
    }),
    ("discarding every change in the tree (checkout/restore .)", |v, a| {
        discards_tree(v, a)
    }),
    (
        "staging the whole tree (git add -A / git add .) — stage only the files you changed",
        |v, a| {
            v == "add"
                && a.iter().all(|w| w.starts_with('-') || is_tree(w))
                && a.iter().any(|w| matches!(*w, "-A" | "--all") || is_tree(w))
        },
    ),
];

/// `.`, `./` or `:/`: a pathspec naming the whole tree.
fn is_tree(w: &str) -> bool {
    matches!(w, "." | "./" | ":/")
}

/// A short-option cluster (`-f`, `-uf`, `-Xdf`) that contains `flag`.
fn cluster_has(w: &str, flag: char) -> bool {
    let Some(rest) = w.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty()
        && !rest.starts_with('-')
        && rest.chars().all(|c| c.is_ascii_alphanumeric())
        && rest.contains(flag)
}

/// A stash that would take or drop the shared stack's top without a name: `git stash`,
/// `git stash pop|drop|clear|apply` with no ref, or a push with only flags and no `-m`.
fn bare_stash(a: &[&str]) -> bool {
    if a.is_empty() || (a.len() == 1 && matches!(a[0], "pop" | "drop" | "clear" | "apply")) {
        return true;
    }
    let flags = if a[0] == "push" { &a[1..] } else { a };
    flags.iter().all(|w| w.starts_with('-'))
        && !flags
            .iter()
            .any(|w| cluster_has(w, 'm') || w.starts_with("--message"))
}

/// `checkout -f`, or a checkout/restore whose last pathspec is the whole tree, unless it only
/// unstages (`restore --staged .` without `--worktree`).
fn discards_tree(v: &str, a: &[&str]) -> bool {
    if v == "checkout" && a.iter().any(|w| cluster_has(w, 'f') || *w == "--force") {
        return true;
    }
    if !matches!(v, "checkout" | "restore") || !a.last().is_some_and(|w| is_tree(w)) {
        return false;
    }
    let has = |names: [&str; 2]| a.iter().any(|w| names.contains(w));
    v == "checkout" || !has(["--staged", "-S"]) || has(["--worktree", "-W"])
}

/// Every `git` call in one segment's words, as (subcommand, its arguments). Global options before
/// the subcommand are skipped, with the value of those that take one as a separate word. A long
/// option the guard does not know might take a value, so both readings are judged: one it doesn't
/// know can never hide the real subcommand.
fn git_calls<'a>(words: &'a [&'a str]) -> Vec<(&'a str, &'a [&'a str])> {
    let mut calls = Vec::new();
    for (i, w) in words.iter().enumerate() {
        if *w == "git" || w.ends_with("/git") {
            verbs_from(words, i + 1, &mut calls);
        }
    }
    calls
}

fn verbs_from<'a>(words: &'a [&'a str], mut j: usize, calls: &mut Vec<(&'a str, &'a [&'a str])>) {
    while let Some(o) = words.get(j).filter(|o| o.starts_with('-')) {
        if VALUED_GLOBALS.contains(o) {
            j += 2;
            continue;
        }
        if o.starts_with("--") && !o.contains('=') && !FLAG_GLOBALS.contains(o) {
            verbs_from(words, j + 2, calls);
        }
        j += 1;
    }
    if let Some(verb) = words.get(j) {
        calls.push((*verb, &words[j + 1..]));
    }
}

/// git's global options whose value can be the next word (`--git-dir=x` forms are one word).
const VALUED_GLOBALS: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--super-prefix",
    "--attr-source",
];

/// git's long global options that never take a value.
const FLAG_GLOBALS: &[&str] = &[
    "--bare",
    "--no-pager",
    "--paginate",
    "--no-replace-objects",
    "--no-lazy-fetch",
    "--no-optional-locks",
    "--no-advice",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--exec-path",
    "--html-path",
    "--man-path",
    "--info-path",
    "--version",
    "--help",
];

/// True when this segment starts a tmux session without `-s`: a bare `tmux` (its default command
/// is new-session) or `new-session`/`new` without the flag. Only tmux in command position counts,
/// after `VAR=x`, `exec`, `command`, `env [-u X]` or `timeout N`; `which tmux` is not a call.
fn unnamed_tmux_session(words: &[&str]) -> bool {
    let mut i = 0;
    while let Some(w) = words.get(i) {
        let assign = w.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty()
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        i += match *w {
            "exec" | "command" | "env" => 1,
            "timeout" | "-u" => 2,
            _ if assign => 1,
            _ => break,
        };
    }
    if words.get(i) != Some(&"tmux") {
        return false;
    }
    let mut rest = &words[i + 1..];
    // `-V` prints the version and exits, whatever follows it.
    let version = |w: &&str| {
        w.strip_prefix('-')
            .and_then(|r| r.strip_suffix('V'))
            .is_some_and(|r| r.chars().all(|c| "2CDlNuv".contains(c)))
    };
    if rest.first().is_some_and(version) {
        return false;
    }
    loop {
        match rest.first() {
            Some(w) if matches!(*w, "-L" | "-S" | "-f" | "-T") => rest = rest.get(2..).unwrap_or(&[]),
            Some(w) if tmux_flags(w, "2CDlNuVv") => rest = &rest[1..],
            _ => break,
        }
    }
    let starts = rest.is_empty() || matches!(rest[0], "new-session" | "new");
    starts && !rest.iter().any(|w| names_session(w))
}

/// `-` followed only by letters from `allowed`.
fn tmux_flags(w: &str, allowed: &str) -> bool {
    w.strip_prefix('-')
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| allowed.contains(c)))
}

/// `-s`, a cluster ending in `s` (`-ds`), or `-s=name`.
fn names_session(w: &str) -> bool {
    let flag = w.split_once('=').map_or(w, |(f, _)| f);
    flag.strip_prefix('-').is_some_and(|r| {
        r.ends_with('s') && !r.starts_with('-') && r.chars().all(|c| c.is_ascii_alphabetic())
    })
}

/// The command with quoted strings blanked to `_`, except the quoted script of `sh -c` /
/// `bash -lc` / …, which is kept on lines of its own. One linear pass: a large heredoc must not
/// slow a hook that runs before every Bash call.
pub(super) fn code_only(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut chars = cmd.chars();
    let mut quote: Option<char> = None;
    let mut keep = false;
    let mut heredocs = Vec::new();
    let mut literal_heredocs = true;
    while let Some(c) = chars.next() {
        match quote {
            None if c == '#' => {
                literal_heredocs = false;
                out.push(c);
            }
            None if c == '<' && chars.as_str().starts_with('<') => {
                if let Some((delimiter, tabs, rest)) = quoted_heredoc(chars.as_str()) {
                    heredocs.push((delimiter, tabs));
                    chars = rest.chars();
                    out.push_str("<<_");
                } else {
                    literal_heredocs = false;
                    out.push(c);
                }
            }
            None if c == '\n' => {
                out.push(c);
                if literal_heredocs {
                    chars = skip_heredocs(chars.as_str(), &heredocs).chars();
                }
                heredocs.clear();
            }
            None if c == '\\' => {
                out.push(c);
                out.extend(chars.next());
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                keep = before_shell_script(&out);
                out.push(if keep { '\n' } else { '_' });
            }
            None => out.push(c),
            Some(q) if c == q => {
                if keep {
                    out.push('\n');
                }
                quote = None;
            }
            Some('"') if c == '\\' => {
                let next = chars.next();
                if keep {
                    out.push(c);
                    out.extend(next);
                }
            }
            Some(_) if keep => out.push(c),
            Some(_) => {}
        }
    }
    out
}

fn quoted_heredoc(rest: &str) -> Option<(&str, bool, &str)> {
    let rest = rest.strip_prefix('<')?;
    let tabs = rest.starts_with('-');
    let rest = rest
        .strip_prefix('-')
        .unwrap_or(rest)
        .trim_start_matches([' ', '\t']);
    let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let rest = &rest[1..];
    let end = rest.find(quote)?;
    let delimiter = &rest[..end];
    let rest = &rest[end + 1..];
    if delimiter.is_empty()
        || delimiter.contains(['\\', '\n'])
        || rest
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace() && !";&|<>()".contains(c))
    {
        return None;
    }
    Some((delimiter, tabs, rest))
}

fn skip_heredocs<'a>(mut rest: &'a str, heredocs: &[(&str, bool)]) -> &'a str {
    // Quoted delimiters disable expansion: their bodies are data, not commands to guard.
    for (delimiter, tabs) in heredocs {
        while !rest.is_empty() {
            let end = rest.find('\n').map_or(rest.len(), |i| i + 1);
            let line = rest[..end].trim_end_matches('\n');
            let line = if *tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            rest = &rest[end..];
            if line == *delimiter {
                break;
            }
        }
    }
    rest
}

/// Does `out` end with `sh -c ` (any of sh/bash/zsh/dash/ksh, any flag cluster holding `c`)?
fn before_shell_script(out: &str) -> bool {
    if !out.ends_with(char::is_whitespace) {
        return false;
    }
    let from = out.len().saturating_sub(64);
    let from = (from..out.len()).find(|&i| out.is_char_boundary(i)).unwrap_or(out.len());
    let mut words = out[from..].split_whitespace().rev();
    let Some(last) = words.next() else {
        return false;
    };
    if !letter_cluster(last) || !last.contains('c') {
        return false;
    }
    for w in words {
        if letter_cluster(w) {
            continue;
        }
        let prog = w.rsplit([';', '&', '|', '(']).next().unwrap_or(w);
        return matches!(prog, "sh" | "bash" | "zsh" | "dash" | "ksh");
    }
    false
}

/// `-` followed by one or more ASCII letters.
fn letter_cluster(w: &str) -> bool {
    w.strip_prefix('-')
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Split code into command segments: `;`, `&&`, `||`, `|`, `&`, `$(`, `(`, `)`, backticks and
/// newlines all end one (`$(` ends at its `(`).
pub(super) fn segments(code: &str) -> Vec<&str> {
    code.split([';', '&', '|', '(', ')', '`', '\n'])
        .filter(|s| !s.trim().is_empty())
        .collect()
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
