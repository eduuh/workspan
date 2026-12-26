use super::*;
use bn_core::test_support::{env_lock, EnvGuard};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub(super) fn fixture() -> (tempfile::TempDir, Config, Vec<EnvGuard>) {
    let dir = tempfile::Builder::new()
        .prefix(".discover-test-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    // Stop git walking into the enclosing checkout without changing process-global ceilings.
    std::fs::write(dir.path().join(".git"), "not a git repository\n").unwrap();
    let shared = dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    let env = vec![
        EnvGuard::set("BN_MCP_SKILLS_DIR", &shared),
        EnvGuard::set("BN_MCP_PERSONAL_SKILLS_DIR", dir.path().join("personal")),
        EnvGuard::set("HOME", dir.path()),
    ];
    for (name, description, keywords) in [
        ("debug", "Reproduce and fix a crash", "crash, regression"),
        ("blog-polish", "Polish a blog post", "blog, prose"),
        (
            "browser-test",
            "Test a browser application",
            "browser, screenshot",
        ),
        ("build", "Build the application", "build, application"),
        ("explore", "Explore an application", "application"),
    ] {
        std::fs::write(
            shared.join(format!("{name}.md")),
            format!(
                "---\ndescription: {description}\nkeywords: [{keywords}]\n---\nBody not for discovery.\n"
            ),
        )
        .unwrap();
    }
    let cfg = bn_core::test_support::config(&dir.path().join("notes"));
    (dir, cfg, env)
}

pub(super) fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                result.insert(path.clone(), Vec::new());
                walk(&path, result);
            } else {
                result.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, &mut result);
    result
}

pub(super) fn repo(root: &Path) -> PathBuf {
    let repo = root.join("project");
    std::fs::create_dir(&repo).unwrap();
    let out = std::process::Command::new("git")
        .args(["init", "-q", "--initial-branch=feature"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    repo
}

#[test]
fn discover_without_task_or_repo_is_safe_and_does_not_list_workflows() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let before = snapshot(dir.path());
    let data = discover(&cfg, &outside, "  ").unwrap();
    assert!(data["context"].is_null());
    assert_eq!(data["task"], "");
    assert_eq!(data["workflows"], json!([]));
    assert_eq!(data["workflows_filtered"], false);
    assert_eq!(data["commands"], json!(["workspan discover '<task>'"]));
    assert!(render(&data).contains("No branch context"));
    assert_eq!(snapshot(dir.path()), before);

    let unknown = discover(&cfg, &outside, "zyxwvu").unwrap();
    assert_eq!(unknown["workflows"], json!([]), "unknown task");
    assert_eq!(unknown["workflows_filtered"], false, "unknown task");
    assert_eq!(unknown["workflows_truncated"], false, "unknown task");
    assert_eq!(unknown["commands"], json!(["workspan skills"]), "unknown task");
    assert!(!render(&unknown).contains("bn goal"), "unknown task");
    assert!(!render(&unknown).contains("bn --cat"), "unknown task");
}

#[test]
fn discover_task_selects_relevant_effective_workflows_and_real_commands() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let repo = repo(dir.path());
    let local = repo.join(".bn/skills");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(
        local.join("debug.md"),
        "---\ndescription: Local crash workflow\nkeywords: [crash]\n---\nLocal body\n",
    )
    .unwrap();
    let before = snapshot(dir.path());
    let data = discover(&cfg, &repo, "fix a crash").unwrap();
    assert_eq!(data["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(data["workflows"][0]["name"], "debug");
    assert_eq!(data["workflows"][0]["scope"], "repo-shared");
    assert_eq!(
        data["workflows"][0]["read_command"],
        "workspan skills render debug"
    );
    assert_eq!(data["workflows"][0]["invoke"]["copilot"], "/debug");
    let output = render(&data);
    assert!(output.contains("Local crash workflow"));
    assert!(!output.contains("blog-polish"));
    assert!(!output.contains("browser-test"));
    assert!(!output.contains("Local body"));
    assert_eq!(snapshot(dir.path()), before);
    assert!(!cfg.personal_root.exists());
    let empty = discover(&cfg, &repo, "").unwrap();
    assert!(empty["context"]["task_id"].is_null());
    assert_eq!(empty["commands"][0], "workspan task list");
    assert_eq!(snapshot(dir.path()), before);
}

#[test]
fn discover_orients_existing_task_without_writing_or_guessing_from_goal() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let repo = repo(dir.path());
    let ctx = resolver::resolve(&cfg, &repo).unwrap();
    let task = bn_core::task_store::capture(&cfg, "Fix a crash", Some(ctx.rb()), "test").unwrap();
    let before = snapshot(dir.path());
    let data = discover(&cfg, &repo, "").unwrap();
    assert_eq!(data["context"]["task_id"], task.id().unwrap());
    assert_eq!(data["context"]["goal"], "Fix a crash");
    assert!(data["context"].get("help").is_none());
    assert_eq!(data["workflows"], json!([]));
    assert_eq!(snapshot(dir.path()), before);
}

#[test]
fn discover_task_results_and_text_are_bounded() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let data = discover(&cfg, &outside, "application").unwrap();
    assert_eq!(data["workflows"].as_array().unwrap().len(), 2);
    assert_eq!(data["workflows"][0]["name"], "build");
    assert_eq!(data["workflows"][1]["name"], "explore");
    assert_eq!(data["workflows_truncated"], false);
    for name in ["application-one", "application-two", "application-three"] {
        native_skill(dir.path(), ".agents/skills", name, "Work on an application");
    }
    let data = discover(&cfg, &outside, "application").unwrap();
    assert_eq!(data["workflows"].as_array().unwrap().len(), 3);
    assert_eq!(data["workflows_truncated"], true);
    assert_eq!(compact(&"é".repeat(200)).chars().count(), TEXT_LIMIT + 1);
    assert_eq!(compact("first\n  second"), "first second");
}

#[test]
fn discover_dominant_merge_conflict_match_excludes_derivative_workflows() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    for (name, description) in [
        ("resolving-merge-conflicts", "Handle merge conflicts"),
        ("dep-prs", "Resolve merge conflicts in dependency PRs"),
        (
            "mine-review-standards",
            "Review merged pull request standards",
        ),
    ] {
        native_skill(dir.path(), ".agents/skills", name, description);
    }
    let catalog = native::catalog(&cfg, &outside, dir.path()).unwrap();
    let infos = catalog.values().map(|s| s.info.clone()).collect::<Vec<_>>();
    let scores = bn_core::skills::rank(&infos, "resolve merge conflicts")
        .into_iter()
        .map(|s| (s.name, s.score.unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        scores,
        [
            ("resolving-merge-conflicts".to_owned(), 14),
            ("dep-prs".to_owned(), 6),
            ("mine-review-standards".to_owned(), 2),
        ]
    );
    let data = discover(&cfg, &outside, "resolve merge conflicts").unwrap();
    assert_eq!(data["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(data["workflows"][0]["name"], "resolving-merge-conflicts");
    assert_eq!(data["workflows"][0]["score"], 14);
    assert_eq!(data["workflows_filtered"], true);
    assert_eq!(data["workflows_truncated"], false);
    assert!(!render(&data).contains("dep-prs"));
    assert!(!render(&data).contains("mine-review-standards"));

    // A confidence exclusion is not a result-cap truncation, even with >3 raw matches.
    for name in ["reports", "history"] {
        native_skill(
            dir.path(),
            ".agents/skills",
            name,
            "Review merged pull requests",
        );
    }
    let data = discover(&cfg, &outside, "resolve merge conflicts").unwrap();
    assert_eq!(data["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(data["workflows_filtered"], true);
    assert_eq!(data["workflows_truncated"], false);
}

#[test]
fn discover_never_reads_or_repairs_malformed_historical_notes() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let repo = repo(dir.path());
    let ctx = resolver::resolve(&cfg, &repo).unwrap();
    let note_path = cfg.artifact_dir(&ctx).join("note.md");
    std::fs::create_dir_all(note_path.parent().unwrap()).unwrap();
    std::fs::write(&note_path, "---\ntodos: [invalid yaml\n---\n").unwrap();
    let before = snapshot(dir.path());
    let data = discover(&cfg, &repo, "").unwrap();
    assert!(data["context"]["task_id"].is_null());
    assert_eq!(snapshot(dir.path()), before);
}

fn native_skill(root: &Path, relative: &str, name: &str, description: &str) {
    let dir = root.join(relative).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {description}\narguments: [task]\n\
             ---\nNative {{{{example}}}}.\n"
        ),
    )
    .unwrap();
}

#[test]
fn discover_maps_each_native_source_to_its_harness_invocations() {
    let _lock = env_lock();
    for (label, in_repo, relatives, name, description, query, invoke, scope, render_has, deduped) in [
        (
            "installed upstream skill deduplicates",
            false,
            &[".agents/skills", ".copilot/skills", ".claude/skills"][..],
            "resolving-merge-conflicts",
            "Resolve git merge conflicts",
            "resolve merge conflicts",
            json!({"copilot": "/resolving-merge-conflicts", "claude": "/resolving-merge-conflicts"}),
            None,
            Some(("/workspan:resolving", false)),
            true,
        ),
        (
            ".agents source is copilot-only",
            false,
            &[".agents/skills"][..],
            "upstream",
            "Resolve git merge conflicts",
            "merge conflicts",
            json!({"copilot": "/upstream", "claude": null}),
            None,
            Some(("not installed", true)),
            false,
        ),
        (
            "project .claude skill reaches both harnesses",
            true,
            &[".claude/skills"][..],
            "merge-local",
            "Resolve local merge conflicts",
            "merge conflicts",
            json!({"copilot": "/merge-local", "claude": "/merge-local"}),
            Some("repo-shared"),
            None,
            false,
        ),
    ] {
        let (dir, cfg, _env) = fixture();
        let cwd = if in_repo {
            repo(dir.path())
        } else {
            let outside = dir.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            outside
        };
        let root = if in_repo { cwd.clone() } else { dir.path().to_path_buf() };
        for relative in relatives {
            native_skill(&root, relative, name, description);
        }
        let before = snapshot(dir.path());
        let data = discover(&cfg, &cwd, query).unwrap();
        let skill = &data["workflows"][0];
        assert_eq!(skill["name"], name, "{label}");
        assert_eq!(skill["invoke"], invoke, "{label}");
        if let Some(scope) = scope {
            assert_eq!(skill["scope"], scope, "{label}");
        }
        if deduped {
            assert_eq!(data["workflows"].as_array().unwrap().len(), 1, "{label}");
            assert!(
                skill["read_command"].as_str().unwrap().starts_with("cat -- "),
                "{label}"
            );
        }
        if let Some((needle, present)) = render_has {
            assert_eq!(render(&data).contains(needle), present, "{label}");
        }
        assert_eq!(snapshot(dir.path()), before, "{label}");
    }
}

#[test]
fn discover_owned_effective_source_wins_over_generated_native_copies() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    native_skill(
        dir.path(),
        ".copilot/skills",
        "debug",
        "Outdated generated crash copy",
    );
    native_skill(
        dir.path(),
        ".claude/skills",
        "debug",
        "Outdated generated crash copy",
    );
    let data = discover(&cfg, &outside, "crash").unwrap();
    assert_eq!(data["workflows"].as_array().unwrap().len(), 1);
    assert_eq!(
        data["workflows"][0]["description"],
        "Reproduce and fix a crash"
    );
    assert_eq!(data["workflows"][0]["invoke"]["claude"], "/workspan:debug");
    assert_eq!(
        data["workflows"][0]["read_command"],
        "workspan skills render debug"
    );
}

#[test]
fn discover_native_metadata_errors_name_the_source() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let source = dir.path().join(".copilot/skills/broken/SKILL.md");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "---\ndescription: [broken yaml\n---\n").unwrap();
    let error = discover(&cfg, &outside, "merge conflicts").unwrap_err();
    assert!(error.contains("broken/SKILL.md"));
    assert!(error.contains("invalid frontmatter"));
}


#[test]
fn discover_skips_a_skills_path_that_is_not_a_directory() {
    let _lock = env_lock();
    let (dir, cfg, _env) = fixture();
    let cwd = repo(dir.path());
    std::fs::create_dir_all(cwd.join(".claude")).unwrap();
    std::fs::write(cwd.join(".claude/skills"), "").unwrap();
    let data = discover(&cfg, &cwd, "crash").unwrap();
    assert_eq!(data["workflows"][0]["name"], "debug");
}
