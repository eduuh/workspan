//! The blog as the documentation of your repos.
//!
//! A post names the repos it documents in its frontmatter, each with the commit it was last
//! checked against:
//!
//! ```yaml
//! repos:
//!   workspan: 1a2b3c4
//! repo_paths:
//!   workspan: [crates/bn-cli/src/cmd/blog.rs]
//! ```
//!
//! Frontmatter is the source of truth. Scoped posts need review after any commit touches their
//! paths; legacy repo-wide posts retain user-facing commit filtering. Tracking writes metadata
//! only, and the repo's README links its published posts.
use std::collections::BTreeMap;

mod repository;
pub use repository::*;
mod tracking;
pub use tracking::{local_post, track, Tracked};

pub const README_START: &str = "<!-- workspan:blog:start -->";
pub const README_END: &str = "<!-- workspan:blog:end -->";

/// `[blog]`: the repo holding the posts, the branch readers see, and where posts are served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlogConfig {
    pub repo: String,
    pub branch: String,
    pub posts_dir: String,
    /// Base URL of a post; the slug is appended.
    pub url: String,
}

impl Default for BlogConfig {
    fn default() -> Self {
        Self {
            repo: "bits-and-atoms".into(),
            branch: "main".into(),
            posts_dir: "posts".into(),
            url: "https://eduuh.com/blog".into(),
        }
    }
}

impl BlogConfig {
    pub fn with(
        repo: Option<String>,
        branch: Option<String>,
        posts_dir: Option<String>,
        url: Option<String>,
    ) -> Self {
        let d = Self::default();
        Self {
            repo: repo.unwrap_or(d.repo),
            branch: branch.unwrap_or(d.branch),
            posts_dir: posts_dir.unwrap_or(d.posts_dir),
            url: url.unwrap_or(d.url).trim_end_matches('/').to_string(),
        }
    }

    pub fn post_url(&self, slug: &str) -> String {
        format!("{}/{slug}", self.url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Post {
    /// File name under the posts dir.
    pub file: String,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub published: bool,
    /// Repo → commit the post was last checked against.
    pub repos: BTreeMap<String, String>,
    /// Optional literal files/directories covered in each repo; absent means repo-wide.
    pub repo_paths: BTreeMap<String, Vec<String>>,
}

#[derive(serde::Deserialize, Default)]
struct RawFrontmatter {
    title: Option<String>,
    slug: Option<String>,
    summary: Option<String>,
    published: Option<bool>,
    status: Option<String>,
    repos: Option<BTreeMap<String, serde_yaml::Value>>,
    #[serde(default)]
    repo_paths: BTreeMap<String, Vec<String>>,
}

/// The frontmatter text and the line range (`---` to `---`, exclusive) it occupies.
fn frontmatter_span(text: &str) -> Option<(usize, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|l| l.trim_end()) != Some("---") {
        return None;
    }
    let end = lines.iter().skip(1).position(|l| l.trim_end() == "---")? + 1;
    Some((1, end))
}

/// Parse a post. `None` when the file has no frontmatter or it is not valid YAML.
pub fn parse_post(file: &str, text: &str) -> Option<Post> {
    let (start, end) = frontmatter_span(text)?;
    let yaml: String = text
        .lines()
        .skip(start)
        .take(end - start)
        .collect::<Vec<_>>()
        .join("\n");
    let raw: RawFrontmatter = serde_yaml::from_str(&yaml).ok()?;
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let repos = raw
        .repos
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| {
            let sha = match v {
                serde_yaml::Value::String(s) => s,
                serde_yaml::Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            (k, sha)
        })
        .collect();
    Some(Post {
        file: file.to_string(),
        slug: raw.slug.unwrap_or_else(|| stem.to_string()),
        title: raw.title.unwrap_or_else(|| stem.to_string()),
        summary: raw.summary.unwrap_or_default().trim().to_string(),
        published: raw.published != Some(false) && raw.status.as_deref() != Some("draft"),
        repos,
        repo_paths: raw.repo_paths,
    })
}

pub fn covers(post: &Post, repo: &str, path: &str) -> bool {
    post.repos.contains_key(repo)
        && post.repo_paths.get(repo).is_none_or(|paths| {
            paths.is_empty()
                || paths.iter().any(|prefix| {
                    let prefix = prefix.trim_end_matches('/');
                    prefix == "." || path == prefix || path.starts_with(&format!("{prefix}/"))
                })
        })
}

pub fn validate_paths(paths: &[String]) -> Result<(), String> {
    if paths.iter().any(|p| {
        p.is_empty()
            || p.starts_with('/')
            || p.contains('\\')
            || p.chars().any(char::is_control)
            || p.split('/')
                .any(|part| part == ".." || part.is_empty() || (part == "." && p != "."))
    }) {
        return Err("coverage paths must be literal repo-relative files or directories (no trailing slash or `..`)".into());
    }
    Ok(())
}

pub fn set_repo_paths(text: &str, repo: &str, paths: &[String]) -> Option<String> {
    let (start, end) = frontmatter_span(text)?;
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    let yaml = lines[start..end].join("\n");
    let mut raw: RawFrontmatter = serde_yaml::from_str(&yaml).ok()?;
    raw.repo_paths.insert(repo.into(), paths.to_vec());
    let replacement =
        serde_yaml::to_string(&BTreeMap::from([("repo_paths", raw.repo_paths)])).ok()?;
    replace_frontmatter_field(text, "repo_paths", &replacement)
}

fn replace_frontmatter_field(text: &str, key: &str, replacement: &str) -> Option<String> {
    let (start, end) = frontmatter_span(text)?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let head = (start..end).find(|&i| {
        lines[i]
            .split_once(':')
            .is_some_and(|(name, _)| name.trim_matches(['\'', '"']) == key)
    });
    let yaml = lines[start..end].join("\n");
    let values: serde_yaml::Value = serde_yaml::from_str(&yaml).ok()?;
    if head.is_none() && values.get(key).is_some() {
        return None;
    }
    let (from, to) = match head {
        Some(head) => {
            let mut to = (head + 1..end)
                .find(|&i| {
                    !lines[i].starts_with([' ', '\t', '#', '-']) && !lines[i].trim().is_empty()
                })
                .unwrap_or(end);
            while to < end
                && serde_yaml::from_str::<serde_yaml::Value>(&lines[head..to].join("\n")).is_err()
            {
                to += 1;
            }
            (head, to)
        }
        None => (end, end),
    };
    lines.splice(from..to, replacement.trim_end().lines().map(str::to_string));
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    parse_post("post", &out).map(|_| out)
}

/// Record `sha` for `repo`, preserving frontmatter outside the `repos:` map.
/// `None` when the post has no frontmatter.
pub fn set_repo_sha(text: &str, repo: &str, sha: &str) -> Option<String> {
    let (start, end) = frontmatter_span(text)?;
    let yaml = text
        .lines()
        .skip(start)
        .take(end - start)
        .collect::<Vec<_>>()
        .join("\n");
    let mut raw: RawFrontmatter = serde_yaml::from_str(&yaml).ok()?;
    let repos = raw.repos.get_or_insert_default();
    repos.insert(repo.into(), serde_yaml::Value::String(sha.into()));
    let replacement = serde_yaml::to_string(&BTreeMap::from([("repos", repos)])).ok()?;
    replace_frontmatter_field(text, "repos", &replacement)
}

/// Whether a commit subject changes what a reader of the docs sees. Conventional `feat` and
/// breaking (`!:`) commits do; other conventional types (`fix`, `chore`, `test`, …) do not. A
/// subject that is not conventional at all counts, since there is no type to rule it out.
pub fn is_user_facing(subject: &str) -> bool {
    let Some((head, _)) = subject.split_once(':') else {
        return true;
    };
    let breaking = head.ends_with('!');
    let kind = head.trim_end_matches('!');
    let kind = kind.split_once('(').map_or(kind, |(k, _)| k);
    if kind.is_empty() || !kind.chars().all(|c| c.is_ascii_alphabetic()) {
        return true;
    }
    breaking || kind == "feat"
}

/// The README block linking `posts`, markers included.
pub fn render_block(cfg: &BlogConfig, posts: &[&Post]) -> String {
    let mut out = String::from(README_START);
    out.push('\n');
    for p in posts {
        out.push_str(&format!("- [{}]({})", p.title, cfg.post_url(&p.slug)));
        if !p.summary.is_empty() {
            let summary = p.summary.split_whitespace().collect::<Vec<_>>().join(" ");
            out.push_str(&format!(" — {summary}"));
        }
        out.push('\n');
    }
    out.push_str(README_END);
    out
}

/// The current block in `readme`, markers included, if it has one.
pub fn current_block(readme: &str) -> Option<&str> {
    let start = readme.find(README_START)?;
    let end = readme[start..].find(README_END)? + start + README_END.len();
    Some(&readme[start..end])
}

/// `readme` with its block replaced by `block`, or a `## Docs` section appended when it has none.
pub fn splice_block(readme: &str, block: &str) -> String {
    match current_block(readme) {
        Some(old) => readme.replacen(old, block, 1),
        None => {
            let mut out = readme.trim_end().to_string();
            out.push_str("\n\n## Docs\n\n");
            out.push_str(block);
            out.push('\n');
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POST: &str = "---\ntitle: Tmux windows\nslug: tmux-windows\npublished: true\nsummary: >-\n  One branch,\n  one window.\ntags:\n  - Tmux\n---\n\nBody\n";

    #[test]
    fn parses_post_without_repos() {
        let p = parse_post("tmux.mdx", POST).unwrap();
        assert_eq!(p.slug, "tmux-windows");
        assert_eq!(p.summary, "One branch, one window.");
        assert!(p.published && p.repos.is_empty());
    }

    #[test]
    fn draft_status_is_unpublished() {
        let p = parse_post("a.mdx", "---\ntitle: A\nstatus: draft\n---\n").unwrap();
        assert!(!p.published);
        assert_eq!(p.slug, "a");
    }

    #[test]
    fn set_repo_sha_adds_then_updates() {
        let added = set_repo_sha(POST, "workspan", "abc1234").unwrap();
        assert!(added.contains("  - Tmux\nrepos:\n  workspan: abc1234\n---\n\nBody\n"));
        let two = set_repo_sha(&added, "keyflow", "1111111").unwrap();
        let bumped = set_repo_sha(&two, "workspan", "def5678").unwrap();
        let p = parse_post("t.mdx", &bumped).unwrap();
        assert_eq!(p.repos["workspan"], "def5678");
        assert_eq!(p.repos["keyflow"], "1111111");
        assert_eq!(bumped.matches("repos:").count(), 1);
    }

    #[test]
    fn coverage_roundtrips_without_touching_other_metadata_or_body() {
        let text = set_repo_sha(POST, "workspan", "abc1234").unwrap();
        let text = set_repo_sha(&text, "other", "def5678").unwrap();
        let text = set_repo_paths(&text, "workspan", &["src/auth".into()]).unwrap();
        let text = set_repo_paths(&text, "other", &["lib".into()]).unwrap();
        let text = set_repo_paths(&text, "workspan", &["src/login.rs".into()]).unwrap();
        let post = parse_post("tmux.mdx", &text).unwrap();
        assert!(text.contains("summary: >-\n  One branch,\n  one window.\ntags:\n  - Tmux\n"));
        assert!(text.ends_with("---\n\nBody\n"));
        assert!(covers(&post, "workspan", "src/login.rs"));
        assert!(!covers(&post, "workspan", "src/login.rs.bak"));
        assert!(covers(&post, "other", "lib/nested/file.rs"));
        assert_eq!(text.matches("repo_paths:").count(), 1);
        assert!(validate_paths(&["../outside".into()]).is_err());
        assert!(validate_paths(&["./src/auth".into()]).is_err());
        let inline = "---\nrepos: {workspan: old, other: keep}\nrepo_paths: {other: [lib]}\ntitle: Inline\n---\nBody\n";
        let updated = set_repo_sha(inline, "workspan", "abcdef0").unwrap();
        let updated = set_repo_paths(&updated, "workspan", &["src/auth".into()]).unwrap();
        let parsed = parse_post("inline.md", &updated).unwrap();
        assert_eq!(parsed.repos["other"], "keep");
        assert_eq!(parsed.repos["workspan"], "abcdef0");
        assert_eq!(parsed.repo_paths["other"], ["lib"]);
        assert_eq!(parsed.title, "Inline");
        let flow = "---\nrepos: {\nworkspan: old,\nother: keep\n}\nrepo_paths: {\nworkspan: [src]\n}\ntitle: Flow\n---\nBody\n";
        let updated = set_repo_sha(flow, "workspan", "abcdef0").unwrap();
        let updated = set_repo_paths(&updated, "workspan", &["src/auth".into()]).unwrap();
        let parsed = parse_post("flow.md", &updated).unwrap();
        assert_eq!(parsed.repos["other"], "keep");
        assert_eq!(parsed.repo_paths["workspan"], ["src/auth"]);
        assert_eq!(parsed.title, "Flow");
    }

    #[test]
    fn user_facing_subjects() {
        assert!(is_user_facing("feat(blog): add stale"));
        assert!(is_user_facing("fix!: drop flag"));
        assert!(is_user_facing("update keymaps"));
        assert!(!is_user_facing("fix(forge): refresh"));
        assert!(!is_user_facing("chore: start branch"));
    }

    #[test]
    fn readme_block_appends_then_replaces() {
        let cfg = BlogConfig::default();
        let p = parse_post("tmux.mdx", POST).unwrap();
        let block = render_block(&cfg, &[&p]);
        assert!(block.contains(
            "- [Tmux windows](https://eduuh.com/blog/tmux-windows) — One branch, one window."
        ));
        let once = splice_block("# repo\n", &block);
        assert!(once.starts_with("# repo\n\n## Docs\n\n<!-- workspan:blog:start -->"));
        let empty = render_block(&cfg, &[]);
        let twice = splice_block(&once, &empty);
        assert_eq!(current_block(&twice), Some(empty.as_str()));
        assert_eq!(twice.matches("## Docs").count(), 1);
    }
}
