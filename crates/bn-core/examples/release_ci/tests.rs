use super::*;
use bn_core::runner::FakeRunner;
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;

const TAG: &str = "v0.10.3";
const SHA: &str = "1234567890123456789012345678901234567890";

#[test]
fn numeric_patch_floor_and_stranded_annotated_tag() {
    let refs = format!(
        "old\trefs/tags/v0.9.8\nobject\trefs/tags/v0.10.2\n{SHA}\trefs/tags/v0.10.2^{{}}\n\
         other\trefs/tags/v9.0.0-rc1\n"
    );
    let git = FakeRunner::new().on(
        "git",
        &["ls-remote", "--tags", "origin", "refs/tags/v*"],
        &refs,
    );
    assert_eq!(next_tag(&git, "new", "0.6.3").unwrap(), (TAG.into(), false));
    assert_eq!(
        next_tag(&git, "new", "1.0.0").unwrap(),
        ("v1.0.0".into(), false)
    );
    assert_eq!(
        next_tag(&git, SHA, "1.0.0").unwrap(),
        ("v0.10.2".into(), true)
    );
}

struct Fixture(RefCell<VecDeque<(&'static str, String)>>);

impl CommandRunner for Fixture {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutput {
        let (expected, stdout) = self
            .0
            .borrow_mut()
            .pop_front()
            .expect("unexpected operation");
        let operation = match (program, args) {
            ("git", ["ls-remote", "--tags", ..]) => "tags",
            ("gh", ["api", "--paginate", ..]) => "view",
            ("gh", ["api", path]) if path.ends_with("/6") => "read published",
            ("gh", ["api", "-X", "DELETE", path]) if path.ends_with("/5") => "remove draft",
            ("gh", ["release", "create", TAG, "--draft", "--target", SHA, ..]) => {
                assert!(args.iter().any(|arg| arg.contains("/main/install.sh")));
                for package in ["bn-cli", "bn-mcp", "tmux-tools", "workspan-config"] {
                    let suffix = format!("/{package}-x86_64-unknown-linux-gnu.tar.xz");
                    assert!(args.iter().any(|arg| arg.ends_with(&suffix)), "{args:?}");
                }
                "create draft"
            }
            ("gh", ["api", "-X", "PATCH", path, "-F", "draft=false", "-f", "make_latest=true"])
                if path.ends_with("/6") =>
            {
                "publish"
            }
            _ => panic!("unexpected {program} {args:?}"),
        };
        assert_eq!(operation, expected);
        CommandOutput {
            success: true,
            stdout,
            ..Default::default()
        }
    }
}

fn fixture() -> (tempfile::TempDir, Files) {
    let root = tempfile::tempdir_in(".").unwrap();
    let target = "x86_64-unknown-linux-gnu";
    let digest = assets::sha256(&b"archive"[..]).unwrap();
    let names = ["bn-cli", "bn-mcp", "tmux-tools", "workspan-config"]
        .map(|app| format!("{app}-{target}.tar.xz"));
    let manifest = names
        .iter()
        .map(|name| format!("{digest}  ./{name}\n"))
        .collect::<String>();
    let pin = assets::sha256(manifest.as_bytes()).unwrap();
    let dir = root.path().join(format!("release-{target}-{pin}"));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join(format!("checksums-{target}.txt")), manifest).unwrap();
    for name in names {
        fs::write(dir.join(name), b"archive").unwrap();
    }
    let files = collect(root.path()).unwrap();
    (root, files)
}

fn release(id: u64, draft: bool, files: &Files) -> serde_json::Value {
    let assets = files
        .iter()
        .map(|(name, asset)| {
            json!({
                "name": name, "state": "uploaded", "digest": asset.digest
            })
        })
        .collect::<Vec<_>>();
    json!({"id": id, "tag_name": TAG, "target_commitish": SHA, "draft": draft, "assets": assets})
}

#[test]
fn retries_only_the_draft_and_verifies_publication_on_the_tagged_commit() {
    let (_dir, files) = fixture();
    let tagged = format!("{SHA}\trefs/tags/{TAG}\n");
    let published = release(6, false, &files);
    let runner = Fixture(RefCell::new(VecDeque::from([
        ("view", json!([release(5, true, &Files::new())]).to_string()),
        ("remove draft", String::new()),
        ("create draft", String::new()),
        ("view", json!([release(6, true, &files)]).to_string()),
        ("tags", String::new()),
        ("publish", String::new()),
        ("read published", published.to_string()),
        ("tags", tagged.clone()),
        ("view", json!([published]).to_string()),
        ("tags", tagged),
    ])));
    publish(&runner, TAG, SHA, "owner/repo", &files).unwrap();
    publish(&runner, TAG, SHA, "owner/repo", &files).unwrap();
    assert!(runner.0.borrow().is_empty());
}

#[test]
fn refuses_incomplete_drafts_and_tags_claimed_during_upload() {
    let (_dir, files) = fixture();
    for (draft, refs) in [
        (release(6, true, &Files::new()), None),
        (
            release(6, true, &files),
            Some(format!("other\trefs/tags/{TAG}\n")),
        ),
    ] {
        let mut steps = VecDeque::from([
            ("view", "[]".to_owned()),
            ("create draft", String::new()),
            ("view", json!([draft]).to_string()),
        ]);
        if let Some(refs) = refs {
            steps.push_back(("tags", refs));
        }
        let runner = Fixture(RefCell::new(steps));
        assert!(publish(&runner, TAG, SHA, "owner/repo", &files).is_err());
        assert!(runner.0.borrow().is_empty());
    }
}
