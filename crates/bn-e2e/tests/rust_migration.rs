//! Run with `cargo test -p bn-e2e --test rust_migration -- --nocapture` to see
//! callers before retiring a program. This is a source inventory, not a shell parser.

use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

const BASELINE: &str = "crates/bn-e2e/rust-migration.baseline";

fn program(path: &str, text: &str) -> bool {
    let extensions = [
        "sh", "bash", "zsh", "ksh", "fish", "ps1", "psm1", "cmd", "bat", "py", "pyw", "exp",
        "tmux", "rb", "pl", "php", "lua", "js", "mjs", "cjs", "ts", "tsx", "jsx", "go", "c", "cc",
        "cpp", "swift", "java", "awk", "nu",
    ];
    let text = text.trim_start_matches('\u{feff}');
    let name = path.rsplit('/').next().unwrap_or_default();
    matches!(name, "Makefile" | "Dockerfile" | "Justfile")
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| extensions.contains(&ext.to_ascii_lowercase().as_str()))
        || (text.starts_with("#!") && !text.starts_with("#!["))
}

fn interpreter(line: &str) -> bool {
    let Some((_, arg)) = line.split_once("Command::new(\"") else {
        return false;
    };
    let executable = arg.split('"').next().unwrap_or_default();
    let names = [
        "sh",
        "bash",
        "zsh",
        "python",
        "python3",
        "pwsh",
        "powershell",
        "node",
    ];
    executable
        .rsplit('/')
        .next()
        .is_some_and(|name| names.contains(&name))
}

fn embedded(path: &str, text: &str) -> usize {
    let rust = path.ends_with(".rs");
    let workflow = path.ends_with(".yml") || path.ends_with(".yaml");
    let markdown = path.ends_with(".md");
    let mut fence = false;
    text.lines()
        .filter(|line| {
            let line = line.trim_start();
            if markdown {
                if line.starts_with("```") {
                    fence = matches!(
                        line.trim_end(),
                        "```sh" | "```bash" | "```shell" | "```zsh" | "```powershell" | "```python"
                    );
                    return false;
                }
                if !fence {
                    return false;
                }
            }
            if line.starts_with("//") || line.starts_with("# ") {
                return false;
            }
            if workflow && (line.starts_with("runs-on:") || line.starts_with("if:")) {
                return false;
            }
            if workflow && (line.contains("run: |") || line.contains("run: >")) {
                return true;
            }
            if rust
                && (interpreter(line)
                    || (line.contains("include_str!(") || line.contains("include_bytes!("))
                        && [".py\"", ".sh\"", ".ps1\""]
                            .iter()
                            .any(|s| line.contains(s)))
            {
                return true;
            }
            if rust && !line.contains([';', '!', '-', '\'', '=']) {
                return false;
            }
            let line = line.split_once(" # ").map_or(line, |(before, _)| before);
            [
                "#!/bin/",
                "#!/usr/bin/",
                "\"sh -c ",
                " sh -c ",
                "sh -lc ",
                "python3 -c ",
                "python -c ",
                "export PATH=",
                "; then",
                "while :;",
                "; exec ",
                "set -eu",
                "trap '",
            ]
            .iter()
            .any(|marker| line.contains(marker))
                || (line.contains("; do") && (line.contains("while ") || line.contains("for ")))
                || (!rust
                    && (line.contains(" && ") || line.contains(" || ") || line.contains(" | ")))
        })
        .count()
}

fn entries(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn embedded_limit(line: &str) -> Option<(&str, usize)> {
    let (count, path) = line.strip_prefix("embedded ")?.split_once(' ')?;
    Some((path, count.parse().ok()?))
}

// A PR must not pass by adding its new exceptions to the baseline in the same commit.
fn check_budget(previous: &BTreeSet<String>, current: &BTreeSet<String>) -> Result<()> {
    let limits: BTreeMap<_, _> = previous.iter().filter_map(|s| embedded_limit(s)).collect();
    for line in current.difference(previous) {
        ensure!(
            embedded_limit(line)
                .is_some_and(|(path, count)| { limits.get(path).is_some_and(|old| count < *old) }),
            "migration allowance grew: {line}"
        );
    }
    Ok(())
}

#[test]
fn a_retirement_cannot_pay_for_a_new_script_or_a_larger_embedded_program() {
    let base = entries("program old.sh\nembedded 2 hook.rs");
    check_budget(&base, &entries("embedded 1 hook.rs")).unwrap();
    assert!(check_budget(&base, &entries("program replacement.sh")).is_err());
    assert!(check_budget(&base, &entries("embedded 3 hook.rs")).is_err());
}

fn tracked(root: &Path) -> Result<BTreeMap<String, String>> {
    let files = Command::new("git")
        .args(["ls-files", "--stage", "-z"])
        .current_dir(root)
        .output()?;
    ensure!(files.status.success(), "cannot inventory the git index");
    let mut entries = BTreeMap::new();
    for row in std::str::from_utf8(&files.stdout)?.split_terminator('\0') {
        let (metadata, path) = row.split_once('\t').context("missing git path")?;
        ensure!(metadata.ends_with(" 0"), "unmerged index entry: {path}");
        ensure!(
            !path.contains(['\r', '\n', '\t']),
            "invalid inventory path: {path:?}"
        );
        entries.insert(path.to_owned(), metadata[..6].to_owned());
    }
    ensure!(!entries.is_empty(), "empty git inventory");
    Ok(entries)
}

// Report all candidates for an ambiguous basename rather than silently picking
// one of e.g. the two mesh.sh files. Qualified references narrow the candidates.
fn callers(path: &str, text: &str, names: &BTreeMap<&str, Vec<&str>>) {
    for (index, line) in text.lines().enumerate() {
        let mut previous = "";
        for token in line
            .split(|c: char| !c.is_ascii_alphanumeric() && !"-._/".contains(c))
            .filter(|s| !s.is_empty())
        {
            let token = token.trim_matches('.');
            let name = token.rsplit('/').next().unwrap_or_default();
            if let Some(targets) = names.get(name) {
                let indirect = matches!(previous, "job" | "run" | "cmd" | "build" | "--job")
                    || line.contains("job_script(")
                    || line.contains("run_job(");
                let qualified = token.trim_start_matches('/');
                let exact = targets.iter().any(|target| target.ends_with(qualified));
                for &target in targets {
                    let reference = if target.ends_with(name) {
                        !exact || target.ends_with(qualified)
                    } else {
                        indirect
                    };
                    if path != target && reference {
                        println!("{target} <- {path}:{}", index + 1);
                    }
                }
            }
            previous = token;
        }
    }
}

#[test]
fn non_rust_inventory_only_shrinks() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut actual = BTreeSet::new();
    let mut sources = Vec::new();
    let report = std::env::args().any(|a| a == "--nocapture");
    for (path, mode) in tracked(&root)? {
        if path == BASELINE {
            continue;
        }
        let file = root.join(&path);
        if mode == "120000" || file.is_symlink() {
            actual.insert(format!("link {path} -> {}", fs::read_link(file)?.display()));
            continue;
        }
        let bytes = fs::read(&file).with_context(|| path.clone())?;
        let text = String::from_utf8_lossy(&bytes);
        if program(&path, &text) {
            actual.insert(format!("program {path}"));
        } else {
            if mode == "100755" {
                actual.insert(format!("executable {path}"));
            }
            let count = embedded(&path, &text);
            if count > 0 {
                actual.insert(format!("embedded {count} {path}"));
            }
        }
        if report {
            sources.push((path, bytes));
        }
    }
    if report {
        let mut names = BTreeMap::<_, Vec<_>>::new();
        for path in actual.iter().filter_map(|s| s.strip_prefix("program ")) {
            let name = path.rsplit('/').next().context("missing file name")?;
            names.entry(name).or_default().push(path);
            if let Some((dir, name)) = path.rsplit_once('/') {
                if matches!(dir, "config/jobs" | "config/cmds" | ".bn/jobs") {
                    if let Some(job) = name.strip_suffix(".sh") {
                        names.entry(job).or_default().push(path);
                    }
                }
            }
        }
        for (path, bytes) in sources {
            callers(&path, &String::from_utf8_lossy(&bytes), &names);
        }
    }
    let expected = entries(&fs::read_to_string(root.join(BASELINE))?);
    if let Some(base) = std::env::var("WORKSPAN_MIGRATION_BASE")
        .ok()
        .filter(|s| !s.is_empty())
    {
        ensure!(
            base.len() == 40 && base.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid migration base"
        );
        let before = Command::new("git")
            .args(["show", &format!("{base}:{BASELINE}")])
            .current_dir(&root)
            .output()?;
        ensure!(
            before.status.success(),
            "cannot read the base migration allowance at {base}"
        );
        check_budget(&entries(std::str::from_utf8(&before.stdout)?), &expected)?;
    }
    let programs = actual
        .iter()
        .filter(|line| line.starts_with("program "))
        .count();
    let markers: usize = actual
        .iter()
        .filter_map(|s| embedded_limit(s))
        .map(|(_, n)| n)
        .sum();
    eprintln!("migration inventory: {programs} program paths, {markers} embedded markers");
    for added in actual.difference(&expected) {
        eprintln!("unreviewed: {added}");
    }
    for retired in expected.difference(&actual) {
        eprintln!("remove stale allowance: {retired}");
    }
    ensure!(expected == actual, "non-Rust inventory changed; migrate new logic to Rust and remove retired entries from {BASELINE}");
    if std::env::var("WORKSPAN_RUST_ONLY").as_deref() == Ok("1") {
        ensure!(
            actual.is_empty(),
            "Rust-only cutover blocked: {} unresolved inventory entries",
            actual.len()
        );
    }
    Ok(())
}
