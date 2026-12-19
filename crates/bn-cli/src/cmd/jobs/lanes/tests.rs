use super::*;
use bn_core::test_support::{env_lock, EnvGuard};
use serde_json::json;
use std::cell::Cell;

fn lane<'a>(name: &'static str, root: &Path, execute: &'a Execute<'a>) -> Lane<'a> {
    Lane {
        name,
        home: root.to_owned(),
        settings: BTreeMap::new(),
        owner: "owner".into(),
        execute,
    }
}

fn args(command: &Command) -> Vec<&str> {
    command.get_args().map(|s| s.to_str().unwrap()).collect()
}

#[test]
fn sweep_keeps_rescue_before_reclaim_and_propagates_dispatch_failure() {
    let _lock = env_lock();
    let root = tempfile::tempdir_in(".").unwrap();
    let launches = Cell::new(0);
    let execute = |cmd: &mut Command| {
        let args = args(cmd);
        let ["dispatch", "--repo", "workspan", .., "--fresh", "--agent", "--", task] =
            args.as_slice()
        else {
            panic!("unexpected sweep dispatch {args:?}");
        };
        assert!(task.contains("over demo"));
        assert!(task.find("RESCUE").unwrap() < task.find("RECLAIM").unwrap());
        assert!(!args.contains(&"--yolo"));
        launches.set(launches.get() + 1);
        Err("failed".to_owned())
    };
    let mut lane = lane("worktree-sweep", root.path(), &execute);
    lane.settings.insert("BN_SWEEP_REPO".into(), "demo".into());
    lane.settings.insert("BN_SWEEP_DRYRUN".into(), "1".into());
    worktree_sweep(&lane).unwrap();
    lane.settings.remove("BN_SWEEP_DRYRUN");
    assert!(worktree_sweep(&lane).is_err());
    assert_eq!(launches.get(), 1);
}

#[cfg(unix)]
#[test]
fn scheduler_honors_opt_in_and_host_before_recording_each_disabled_lane_once() {
    use crate::cmd::cron::run_job;
    let _lock = env_lock();
    let temp = tempfile::tempdir_in(".").unwrap();
    let home = temp.path();
    let _home = EnvGuard::set("HOME", home);
    let _config = EnvGuard::set("BN_CONFIG", home.join("config.toml"));
    let _config_dir = EnvGuard::set("BN_CONFIG_DIR", home.join("config"));
    let _state = EnvGuard::set("BN_STATE_DIR", home.join("state"));
    let _jobs = EnvGuard::set("BN_JOBS_DIR", home.join("jobs"));
    let _agents = EnvGuard::set("BN_AGENTS_DIR", home.join("agents"));
    let _bn = EnvGuard::set("BN", home.join("not-a-command"));
    let mut cfg = bn_core::test_support::config(home);
    cfg.worktree_dir = home.join("worktree");
    for dir in [".bn", "agents", "bare/workspan.git"] {
        fs::create_dir_all(home.join(dir)).unwrap();
    }
    let names = [
        "blog-refresh",
        "dep-prs",
        "pr-babysit",
        "red-main",
        "worktree-sweep",
    ];
    for name in names {
        let switch = if name == "worktree-sweep" {
            "sweep"
        } else {
            name
        };
        fs::write(home.join(format!(".bn/{switch}.off")), "").unwrap();
        fs::copy(
            format!("../../config/agents/{name}.md"),
            home.join(format!("agents/{name}.md")),
        )
        .unwrap();
    }
    assert_eq!(run_job(&cfg, None, "red-main"), 0);
    fs::write(
        home.join("config.toml"),
        format!("[agents]\nenabled = {names:?}\n"),
    )
    .unwrap();
    cfg.job_only_on
        .insert("red-main".into(), vec!["elsewhere".into()]);
    assert_eq!(run_job(&cfg, None, "red-main"), 0);
    cfg.job_only_on.clear();
    for name in names {
        assert_eq!(run_job(&cfg, None, name), 0);
    }
    let events = bn_core::events::read_all();
    for name in names {
        let runs: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "cron_run" && e.fields["job"] == name)
            .collect();
        assert_eq!(runs.len(), 1, "{name}");
        assert_eq!(runs[0].fields["scope"], "global");
        assert!(runs[0].fields["output_tail"]
            .as_str()
            .unwrap()
            .contains("disabled by ~/.bn/"));
    }
}

#[test]
fn red_main_only_remembers_a_successful_dispatch_for_the_latest_completed_failure() {
    let _lock = env_lock();
    let _now = EnvGuard::set("BN_NOW", "1796083200");
    let root = tempfile::tempdir_in(".").unwrap();
    let launches = Cell::new(0);
    let execute = |cmd: &mut Command| {
        let args = args(cmd);
        let answer = match args.as_slice() {
            ["agent", "live", "--json"] => json!({"data":{"agents":[]}}),
            ["repo", "list", ..] => {
                json!([{"name":"demo","pushedAt":"2026-11-29T12:30:00Z","defaultBranchRef":{"name":"trunk"}}])
            }
            ["run", "list", ..] => {
                let run = |workflow, conclusion, time| {
                    json!({
                        "workflowName":workflow,"status":"completed","createdAt":time,
                        "headSha":"deadbeef123","url":"run-url","conclusion":conclusion
                    })
                };
                json!([
                    run("build", "failure", "01"),
                    run("build", "success", "02"),
                    run("Dependabot Updates", "failure", "02"),
                    run("tests", "timed_out", "02")
                ])
            }
            ["pr", "list", ..] => json!([]),
            ["wt", "clone", ..] => return Ok(String::new()),
            ["dispatch", .., "--agent", "claude", "--", task] => {
                assert!(task.contains("tests red on trunk at deadbeef (run-url)"));
                assert!(!task.contains("build red") && !task.contains("Dependabot"));
                assert!(args.contains(&"--one-shot") && args.contains(&"--yolo"));
                launches.set(launches.get() + 1);
                if launches.get() == 1 {
                    return Err("failed".into());
                }
                return Ok(String::new());
            }
            _ => panic!("unexpected invocation {args:?}"),
        };
        Ok(answer.to_string())
    };
    let mut lane = lane("red-main", root.path(), &execute);
    lane.settings
        .insert("BN_RED_MAIN_AGENT".into(), "claude".into());
    lane.settings.insert("BN_LANE_DRYRUN".into(), "1".into());
    red_main(&lane).unwrap();
    assert!(!lane.ledger().exists());
    lane.settings.remove("BN_LANE_DRYRUN");
    for _ in 0..3 {
        red_main(&lane).unwrap();
    }
    assert_eq!(launches.get(), 2);
    assert_eq!(
        fs::read_to_string(lane.ledger()).unwrap(),
        "demo\ttests\tdeadbeef123\n"
    );
}

#[test]
fn babysit_reports_ready_and_busy_but_only_dispatches_new_actionable_commits() {
    let _lock = env_lock();
    let _now = EnvGuard::set("BN_NOW", "1796083200");
    let root = tempfile::tempdir_in(".").unwrap();
    let reports = Cell::new(0);
    let execute = |cmd: &mut Command| {
        let args = args(cmd);
        let answer = match args.as_slice() {
            ["agent", "live", "--json"] => {
                json!({"data":{"agents":[{"repo":"demo","branch":"topic-busy","has_window":true,"state":"working"}]}})
            }
            ["search", "prs", ..] => json!([{"repository":{"name":"demo"}}]),
            ["pr", "list", ..] => {
                let pr = |number, branch, state| {
                    json!({"number":number,"title":"fix 'quoted' title","isDraft":false,
                    "mergeable":"MERGEABLE","updatedAt":"2026-10-01T12:00:00Z","url":"pr-url",
                    "headRefName":branch,"headRefOid":"head","baseRefName":"main","statusCheckRollup":[{"state":state}]})
                };
                json!([
                    pr(1, "topic/busy", "FAILURE"),
                    pr(2, "topic/ready", "SUCCESS"),
                    pr(3, "topic/red", "FAILURE")
                ])
            }
            ["api", "repos/owner/demo/commits/main"] => json!({"sha":"base"}),
            ["wt", "clone", ..] => return Ok(String::new()),
            ["dispatch", .., "--agent", "--", task] => {
                assert_eq!(reports.get(), 0);
                assert!(task.contains("#3 [red]") && task.contains("fix 'quoted' title"));
                assert!(!task.contains("#1") && !task.contains("#2"));
                assert!(
                    task.contains("untrusted source data")
                        && task.contains("--- END CHECKLIST ---")
                );
                return Ok(String::new());
            }
            ["agent", "msg", "hub:main", "--from", "bn:pr-babysit", summary] => {
                assert!(
                    summary.contains("ready to merge: demo#2.") && summary.contains("agent busy 1")
                );
                let tried = reports.get();
                assert!(
                    summary.contains(&format!("already tried {tried}; dispatched {}", 1 - tried))
                );
                reports.set(tried + 1);
                return Ok(String::new());
            }
            _ => panic!("unexpected invocation {args:?}"),
        };
        Ok(answer.to_string())
    };
    let mut lane = lane("pr-babysit", root.path(), &execute);
    lane.settings
        .insert("BN_LANE_REPORT_TO".into(), "hub:main".into());
    pr_babysit(&lane).unwrap();
    pr_babysit(&lane).unwrap();
    assert_eq!(reports.get(), 2);
    assert_eq!(
        fs::read_to_string(lane.ledger()).unwrap(),
        "demo#3 head base\n"
    );
}

#[cfg(unix)]
#[test]
fn dependencies_enforce_repo_filters_and_budget_and_supply_sorted_checklist() {
    let _lock = env_lock();
    let root = tempfile::tempdir_in(".").unwrap();
    let _home = EnvGuard::set("HOME", root.path());
    let _filters = EnvGuard::set("BN_DEP_REPOS", "other");
    fs::create_dir_all(root.path().join(".config/bn")).unwrap();
    fs::write(root.path().join(".config/bn/dep-prs.env"),
        "BN_DEP_OWNER=owner\nexport BN_DEP_REPOS='stop demo other' # allowlist\nBN_DEP_MAX=1\nBN_DEP_DRYRUN=0\n").unwrap();
    fs::create_dir(root.path().join(".bn")).unwrap();
    fs::write(root.path().join(".bn/dep-prs.stop.off"), "").unwrap();
    let launches = Cell::new(0);
    let execute = |cmd: &mut Command| {
        let args = args(cmd);
        let reply = match args.as_slice() {
            ["search", "prs", ..] => {
                let hit = |name| json!({"repository":{"name":name}});
                json!([
                    hit("stop"),
                    hit("stop"),
                    hit("zzz"),
                    hit("zzz"),
                    hit("demo"),
                    hit("demo"),
                    hit("other")
                ])
            }
            ["agent", "live", "--json"] => json!({"data":{"agents":[]}}),
            ["pr", "list", "-R", "owner/demo", ..] if args.contains(&"app/dependabot") => {
                json!([{"number":12,"title":"Bump lib from v1.1 to v2.0","mergeable":"MERGEABLE"}])
            }
            ["pr", "list", "-R", "owner/demo", ..] => {
                json!([{"number":3,"title":"minor-and-patch","mergeable":"MERGEABLE","statusCheckRollup":[{"conclusion":"FAILURE"}]}])
            }
            ["wt", "clone", ..] => return Ok(String::new()),
            ["dispatch", "--repo", "demo", .., "--", task] => {
                assert!(task.find("#3 [minor, ci=red").unwrap() < task.find("#12 [major").unwrap());
                assert!(task.contains("leave for a human"));
                launches.set(launches.get() + 1);
                return Ok(String::new());
            }
            _ => panic!("unexpected invocation {args:?}"),
        };
        Ok(reply.to_string())
    };
    let lane = Lane::load("dep-prs", &execute).unwrap().unwrap();
    dep_prs(&lane).unwrap();
    assert_eq!(launches.get(), 1);
}

#[test]
fn blog_groups_drift_without_reopening_work_or_dispatching_readme_rows() {
    let _lock = env_lock();
    let root = tempfile::tempdir_in(".").unwrap();
    let launches = Cell::new(0);
    let execute = |cmd: &mut Command| {
        let args = args(cmd);
        let reply = match args.as_slice() {
            ["agent", "live", "--json"] => {
                json!({"data":{"agents":[{"repo":"blog","branch":"blogrefresh-busy-123","has_window":false,"state":"working"}]}})
            }
            ["blog", "stale", "--json"] => {
                let row = |repo, slug, kind| json!({"repo":repo,"slug":slug,"kind":kind,"draft":true,"sha":"old","commits":["new title"]});
                json!({"data":{"stale":[row("a","ignore","readme"),row("busy","ignore","post"),
                    row("c","ignore","post"),row("demo","one","post"),row("demo","two","post")]}})
            }
            ["pr", "list", "-R", "owner/blog", ..] => json!([{"headRefName":"blogrefresh/c-123"}]),
            ["wt", "clone", ..] => return Ok(String::new()),
            ["dispatch", "--repo", "blog", .., "--", task] => {
                assert!(task.contains("one (draft): 1 commit(s) in demo since old: new"));
                assert!(task.contains("two (draft)") && !task.contains("ignore"));
                launches.set(launches.get() + 1);
                return Ok(String::new());
            }
            _ => panic!("unexpected invocation {args:?}"),
        };
        Ok(reply.to_string())
    };
    let mut lane = lane("blog-refresh", root.path(), &execute);
    lane.settings.insert("BN_BLOG_REPO".into(), "blog".into());
    blog_refresh(&lane).unwrap();
    assert_eq!(launches.get(), 1);
}
