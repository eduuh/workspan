#![allow(
    clippy::panic_in_result_fn,
    reason = "assertions report test failures; Result propagates sandbox setup errors"
)]

//! An agent shown another repo's work goes and does it, so every listing answers for the repo it
//! is run in unless asked for `--repo all`.
//! Run with: `cargo test -p bn-e2e --test repo_scope -- --ignored --test-threads=1`

use bn_e2e::Sandbox;

const LISTINGS: &[&[&str]] = &[
    &["task", "--json"],
    &["task", "--all", "--json"],
    &["task", "triage", "--json"],
    &["next", "--json"],
    &["daily", "--json"],
    &["attn", "--json"],
    &["attn", "list", "--json"],
    &["worktrees", "--json"],
];

#[test]
#[ignore = "e2e: needs a built workspan binary"]
fn listings_show_only_the_repo_they_run_in() -> anyhow::Result<()> {
    let sb = Sandbox::new()?;
    for (repo, word) in [("repo", "mineword"), ("other", "strayword")] {
        let task = format!("{word} task repo:{repo} branch:{word} day:2026-01-01");
        sb.workspan(["task", "add", &task])?.expect_success()?;
        let item = format!("{word} item");
        sb.workspan(["attn", "add", &item, "--repo", repo, "--branch", word])?
            .expect_success()?;
    }

    let bin = sb.path("home/.config/bn/workspan");
    let list = |args: &[&str], in_repo: bool| -> anyhow::Result<String> {
        let mut cmd = sb.command(&bin);
        if !in_repo {
            cmd.current_dir(sb.root());
        }
        let out = cmd.args(args).output()?;
        assert!(out.status.success(), "{args:?} failed: {out:?}");
        Ok(String::from_utf8(out.stdout)?)
    };

    for args in LISTINGS {
        let here = list(args, true)?;
        assert!(here.contains("mineword"), "{args:?} lost this repo: {here}");
        assert!(!here.contains("strayword"), "{args:?} leaked: {here}");

        let all = list(&[*args, &["--repo", "all"]].concat(), true)?;
        assert!(all.contains("strayword"), "{args:?} --repo all: {all}");

        let outside = list(args, false)?;
        assert!(outside.contains("strayword"), "{args:?} outside: {outside}");
    }

    let brief = list(&["doctor", "--json"], true)?;
    assert!(
        brief.contains("mineword") && !brief.contains("strayword"),
        "{brief}"
    );
    Ok(())
}
