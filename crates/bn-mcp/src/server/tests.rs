use super::*;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run fixture git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn worktree(root: &Path, repo: &str, branch: &str) -> PathBuf {
    let dir = root.join(repo).join(branch);
    std::fs::create_dir_all(&dir).expect("create fixture worktree");
    git(&dir, &["init", "--quiet", "--initial-branch", branch]);
    git(
        &dir,
        &[
            "-c",
            "user.name=bn-test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    dir
}

#[test]
fn each_server_resolves_only_its_launch_worktree() {
    let root = tempfile::tempdir().expect("tempdir");
    let worktrees = root.path().join("worktrees");
    let cfg = Config {
        worktree_dir: worktrees.clone(),
        ..bn_core::test_support::config(root.path())
    };
    let first = BnServer::new(cfg.clone(), worktree(&worktrees, "first", "topic"), vec![]);
    let second = BnServer::new(cfg, worktree(&worktrees, "second", "main"), vec![]);

    let here = first.resolve().expect("first scope");
    assert_eq!((&*here.repo, &*here.branch), ("first", "topic"));
    let there = second.resolve().expect("second scope");
    assert_eq!((&*there.repo, &*there.branch), ("second", "main"));

    git(&first.worktree, &["checkout", "--quiet", "-b", "next"]);
    assert_eq!(first.resolve().expect("updated branch").branch, "next");
    assert_eq!(second.resolve().expect("unchanged scope").branch, "main");
}

#[test]
fn missing_worktree_and_detached_head_fail_closed() {
    let root = tempfile::tempdir().expect("tempdir");
    let cfg = bn_core::test_support::config(root.path());
    let missing = BnServer::new(cfg.clone(), root.path().to_path_buf(), vec![]);
    assert!(missing.resolve().is_err());

    let dir = worktree(&root.path().join("worktrees"), "repo", "main");
    git(&dir, &["checkout", "--quiet", "--detach"]);
    let detached = BnServer::new(cfg, dir, vec![]);
    assert!(detached.resolve().is_err());
}

#[tokio::test]
async fn blog_tools_fail_closed_outside_their_launch_scope() {
    let root = tempfile::tempdir().unwrap();
    let cfg = bn_core::test_support::config(root.path());
    let missing = BnServer::new(cfg.clone(), root.path().to_path_buf(), vec![]);
    assert!(missing
        .workspan_blog(Parameters(BlogArgs { limit: None }))
        .await
        .is_err());
    let server = BnServer::new(
        cfg,
        worktree(&root.path().join("worktrees"), "app", "main"),
        vec![],
    );
    let error = server
        .workspan_blog_track(Parameters(BlogTrackArgs {
            slug: "login".into(),
            repo: "app".into(),
            reviewed_commit: "abcdef0".into(),
            paths: None,
        }))
        .await
        .unwrap_err();
    assert!(error.message.contains("configured blog repo"));
}

#[test]
fn blog_mcp_tracks_an_approved_post_and_returns_repo_scoped_topic_evidence() {
    let _lock = bn_core::test_support::env_lock();
    let _env = bn_core::test_support::EnvGuard::remove("WT_ROOT");
    let root = tempfile::tempdir().unwrap();
    let cfg = Config {
        worktree_dir: root.path().join("worktree"),
        blog: bn_core::blog::BlogConfig {
            repo: "blog".into(),
            ..Default::default()
        },
        ..bn_core::test_support::config(root.path())
    };
    let app = worktree(&cfg.worktree_dir, "app", "main");
    let blog = worktree(&cfg.worktree_dir, "blog", "main");
    let save = |dir: &Path| {
        git(dir, &["add", "."]);
        git(
            dir,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "feat: export reports",
            ],
        );
    };
    std::fs::write(app.join("export.rs"), "pub fn export() {}\n").unwrap();
    save(&app);
    let app_bare = root.path().join("bare/app.git");
    let blog_bare = root.path().join("bare/blog.git");
    git(
        root.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            app_bare.to_str().unwrap(),
        ],
    );
    git(
        root.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "--initial-branch=main",
            blog_bare.to_str().unwrap(),
        ],
    );
    git(
        &app,
        &["push", "--quiet", app_bare.to_str().unwrap(), "HEAD:main"],
    );
    git(
        &blog,
        &["push", "--quiet", blog_bare.to_str().unwrap(), "HEAD:main"],
    );
    let base = bn_core::blog::git(&app, &["rev-parse", "HEAD"]).unwrap();
    let app_server = BnServer::new(cfg.clone(), app, vec![]);
    let blog_server = BnServer::new(cfg, blog.clone(), vec![]);
    std::fs::create_dir_all(blog.join("posts")).unwrap();
    std::fs::write(
        blog.join("posts/export.mdx"),
        "---\nslug: export\nstatus: draft\n---\nBody\n",
    )
    .unwrap();

    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let before = app_server
                .workspan_blog(Parameters(BlogArgs { limit: None }))
                .await
                .unwrap()
                .structured_content
                .unwrap();
            assert_eq!(before["repo"], "app");
            assert_eq!(before["suggestions"][0]["paths"][0], "export.rs");
            assert_eq!(before["suggestions"][0]["commit"], base.trim());
            blog_server
                .workspan_blog_track(Parameters(BlogTrackArgs {
                    slug: "export".into(),
                    repo: "app".into(),
                    reviewed_commit: base.trim().into(),
                    paths: Some(vec!["export.rs".into()]),
                }))
                .await
                .unwrap();
            save(&blog);
            git(
                &blog,
                &["push", "--quiet", blog_bare.to_str().unwrap(), "HEAD:main"],
            );
            let after = app_server
                .workspan_blog(Parameters(BlogArgs { limit: None }))
                .await
                .unwrap()
                .structured_content
                .unwrap();
            assert_eq!(after["posts"][0]["published"], false);
            assert_eq!(after["posts"][0]["repo_paths"]["app"][0], "export.rs");
            assert!(after["suggestions"].as_array().unwrap().is_empty());
            assert!(after["stale"].as_array().unwrap().is_empty());
        });
    assert!(std::fs::read_to_string(blog.join("posts/export.mdx"))
        .unwrap()
        .ends_with("\nBody\n"));
}

#[cfg(unix)]
#[tokio::test]
async fn bn_cmd_lists_and_runs_a_branch_command_with_its_args() {
    let root = tempfile::tempdir().expect("tempdir");
    let worktrees = root.path().join("worktrees");
    let cfg = Config {
        worktree_dir: worktrees.clone(),
        ..bn_core::test_support::config(root.path())
    };
    let server = BnServer::new(cfg, worktree(&worktrees, "repo", "topic"), vec![]);
    let dir = server
        .cfg
        .artifact_dir(&server.resolve().expect("scope"))
        .join("cmds");
    std::fs::create_dir_all(&dir).expect("cmds dir");
    std::fs::write(
        dir.join("greet.sh"),
        "# description: Say hi\necho \"hi $1 on $BN_CMD_BRANCH\"\n",
    )
    .expect("write cmd");

    let call = |name: Option<&str>, args: &[&str]| {
        server.workspan_cmd(Parameters(CmdArgs {
            name: name.map(str::to_string),
            args: args.iter().map(|a| a.to_string()).collect(),
            timeout_secs: None,
        }))
    };
    let listed = call(None, &[])
        .await
        .expect("list")
        .structured_content
        .expect("json");
    let greet = listed["commands"]
        .as_array()
        .expect("commands")
        .iter()
        .find(|c| c["name"] == "greet")
        .expect("greet listed");
    assert_eq!(
        (&greet["scope"], &greet["description"]),
        (&json!("branch"), &json!("Say hi"))
    );

    let ran = call(Some("greet"), &["you"])
        .await
        .expect("run")
        .structured_content
        .expect("json");
    assert_eq!(
        (&ran["exit_code"], &ran["stdout"]),
        (&json!(0), &json!("hi you on topic\n"))
    );
    assert!(call(Some("nope"), &[]).await.is_err());
}

#[tokio::test]
async fn links_can_be_searched_without_session_artifacts() {
    let root = tempfile::tempdir().expect("tempdir");
    let worktrees = root.path().join("worktrees");
    let cfg = Config {
        worktree_dir: worktrees.clone(),
        ..bn_core::test_support::config(root.path())
    };
    let server = BnServer::new(cfg, worktree(&worktrees, "repo", "topic"), vec![]);
    let data = |r: Result<CallToolResult, ErrorData>| {
        r.expect("tool ok").structured_content.expect("json")
    };

    links::add(
        &server.cfg,
        "https://example.com/dash",
        Some("perf dashboard"),
        &["ops".into()],
        None,
        None,
        "2026-10-10",
    )
    .unwrap();
    links::add(
        &server.cfg,
        "https://example.com/docs",
        Some("api docs"),
        &[],
        None,
        None,
        "2026-10-10",
    )
    .unwrap();
    let search = |query: Option<&str>, tag: Option<&str>| {
        server.workspan_links_search(Parameters(LinksSearchArgs {
            query: query.map(str::to_string),
            tag: tag.map(str::to_string),
            limit: None,
        }))
    };
    let found = data(search(Some("DASH"), None).await);
    assert_eq!(found["items"].as_array().unwrap().len(), 1);
    assert_eq!(found["items"][0]["name"], json!("perf dashboard"));
    assert_eq!(
        data(search(None, Some("ops")).await)["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        data(search(None, None).await)["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let artifacts = server.cfg.artifact_dir(&server.resolve().unwrap());
    assert!(!artifacts.join("note.md").exists());
    assert!(!artifacts.join("note.yaml").exists());
    assert!(!artifacts.join("handoff.json").exists());
}

#[test]
fn mcp_saves_working_links_idempotently_and_searches_them_outside_a_worktree() {
    let _lock = bn_core::test_support::env_lock();
    let root = tempfile::tempdir().expect("tempdir");
    let config_file = root.path().join("config.toml");
    std::fs::write(&config_file, "[links]\ntags = [\"code\"]\n").unwrap();
    let _config = bn_core::test_support::EnvGuard::set("BN_CONFIG", &config_file);
    let cfg = bn_core::test_support::config(root.path());
    let server = BnServer::new(cfg, root.path().to_path_buf(), vec![]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let save = |url: &str, name: Option<&str>| {
            server.workspan_links_add(Parameters(LinksAddArgs {
                url: url.into(),
                category: "code".into(),
                name: name.map(str::to_string),
                tags: vec!["review".into()],
                repo: None,
                ttl: None,
            }))
        };
        let first = save("https://GITHUB.com:443/owner/repo/pull/42", Some("Fix"))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let again = save(
            "https://github.com/owner/repo/pull/42#discussion_r123",
            None,
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
        assert_eq!(first["id"], again["id"]);
        let found = server
            .workspan_links_search(Parameters(LinksSearchArgs {
                query: Some("Fix".into()),
                tag: Some("code".into()),
                limit: None,
            }))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(found["items"].as_array().unwrap().len(), 1);
        assert_eq!(
            found["items"][0]["url"],
            "https://github.com/owner/repo/pull/42"
        );
        assert_eq!(found["items"][0]["name"], "Fix");
        assert_eq!(links::read(&server.cfg).len(), 1);
    });
}

#[test]
fn advertised_tools_exclude_session_note_runtime() {
    let mut names: Vec<_> = BnServer::all_tools()
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "workspan_blog",
            "workspan_blog_track",
            "workspan_cmd",
            "workspan_links_add",
            "workspan_links_search",
            "workspan_ref",
            "workspan_ref_append",
            "workspan_repos"
        ]
    );
}

// Sync on purpose: the env lock must not be held across an await.
#[test]
fn repos_lists_cloned_repos_without_a_branch_scope() {
    let _lock = bn_core::test_support::env_lock();
    let _env = bn_core::test_support::EnvGuard::remove("WT_ROOT");
    let root = tempfile::tempdir().expect("tempdir");
    let cfg = Config {
        worktree_dir: root.path().join("worktree"),
        ..bn_core::test_support::config(root.path())
    };
    let bare = root.path().join("bare/alpha.git");
    std::fs::create_dir_all(&bare).expect("create bare dir");
    git(
        &bare,
        &["init", "--quiet", "--bare", "--initial-branch=main"],
    );
    // Launched outside any git worktree: the listing must not need a resolved branch.
    let server = BnServer::new(cfg, root.path().to_path_buf(), vec![]);

    let out = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(server.workspan_repos())
        .expect("list repos")
        .structured_content
        .expect("json");

    assert_eq!(out["dir"], json!(root.path().join("bare")));
    assert_eq!(out["repos"][0]["repo"], "alpha");
    assert_eq!(out["repos"][0]["default_branch"], "main");
    assert_eq!(out["repos"].as_array().map(Vec::len), Some(1));
}
