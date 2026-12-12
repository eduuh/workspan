use super::*;
use crate::test_support::{config, env_lock, EnvGuard};

fn run(dir: &Path, args: &[&str]) -> String {
    git(dir, args).unwrap_or_else(|| panic!("fixture git {args:?}"))
}

fn commit(dir: &Path, file: &str, subject: &str) -> String {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, subject).unwrap();
    run(dir, &["add", "."]);
    run(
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
            subject,
        ],
    );
    run(dir, &["rev-parse", "HEAD"]).trim().into()
}

fn repo(root: &Path, name: &str) -> std::path::PathBuf {
    let dir = root.join("bare").join(format!("{name}.git"));
    std::fs::create_dir_all(&dir).unwrap();
    run(&dir, &["init", "-q", "--bare", "--initial-branch=main"]);
    let tree = root.join("worktree").join(name).join("main");
    run(
        &dir,
        &[
            "worktree",
            "add",
            "--quiet",
            "--orphan",
            "-b",
            "main",
            tree.to_str().unwrap(),
        ],
    );
    tree
}

#[test]
fn review_tracks_only_covered_changes_and_proposes_uncovered_topics() {
    let _lock = env_lock();
    let _env = EnvGuard::remove("WT_ROOT");
    let root = tempfile::tempdir().unwrap();
    let cfg = Config {
        worktree_dir: root.path().join("worktree"),
        blog: super::super::BlogConfig {
            repo: "blog".into(),
            ..Default::default()
        },
        ..config(root.path())
    };
    let app = repo(root.path(), "app");
    let base = commit(&app, "src/auth/login.rs", "feat: login");
    let blog_tree = repo(root.path(), "blog");
    commit(&blog_tree, "README.md", "chore: blog");
    std::fs::create_dir_all(blog_tree.join("posts")).unwrap();
    std::fs::write(
        blog_tree.join("posts/auth.mdx"),
        "---\ntitle: Login\nslug: login\n---\n\nKeep this body.\n",
    )
    .unwrap();
    let tracked = blog::track(
        &cfg,
        &blog_tree,
        "login",
        "app",
        &base,
        Some(&["src/auth".into()]),
    )
    .unwrap();
    assert_eq!(tracked.commit, base);
    commit(&blog_tree, "README.md", "chore: track login");
    let clean = review(&cfg, "app", 10).unwrap();
    assert!(clean.stale.is_empty());
    assert!(clean.suggestions.is_empty());

    let export = commit(&app, "src/export.rs", "feat: export reports");
    let unrelated = review(&cfg, "app", 10).unwrap();
    assert!(unrelated.stale.is_empty());
    assert_eq!(unrelated.suggestions.len(), 1);
    assert_eq!(unrelated.suggestions[0].commit, export);
    assert_eq!(unrelated.suggestions[0].paths, ["src/export.rs"]);

    let fix = commit(&app, "src/auth/login.rs", "fix: reject expired login");
    let changed = review(&cfg, "app", 10).unwrap();
    assert_eq!(changed.stale.len(), 1);
    assert!(changed.stale[0].commits[0].starts_with(&fix[..7]));
    assert_eq!(changed.suggestions.len(), 1);
    assert!(std::fs::read_to_string(blog_tree.join("posts/auth.mdx"))
        .unwrap()
        .ends_with("\nKeep this body.\n"));

    blog::track(&cfg, &blog_tree, "login", "app", &fix, None).unwrap();
    commit(&blog_tree, "README.md", "chore: reviewed login");
    assert!(review(&cfg, "app", 10).unwrap().stale.is_empty());
}

#[cfg(unix)]
#[test]
fn tracking_refuses_symlinked_posts_without_modifying_the_target() {
    let _lock = env_lock();
    let _env = EnvGuard::remove("WT_ROOT");
    let root = tempfile::tempdir().unwrap();
    let cfg = Config {
        worktree_dir: root.path().join("worktree"),
        ..config(root.path())
    };
    let app = repo(root.path(), "app");
    let base = commit(&app, "lib.rs", "feat: init");
    let tree = repo(root.path(), "blog");
    commit(&tree, "README.md", "chore: blog");
    std::fs::create_dir_all(tree.join("posts")).unwrap();
    let outside = root.path().join("outside.mdx");
    let original = "---\nslug: linked\n---\nBody\n";
    std::fs::write(&outside, original).unwrap();
    std::os::unix::fs::symlink(&outside, tree.join("posts/linked.mdx")).unwrap();
    assert!(blog::track(&cfg, &tree, "linked", "app", &base, None)
        .unwrap_err()
        .contains("symlink"));
    assert_eq!(std::fs::read_to_string(outside).unwrap(), original);
}
