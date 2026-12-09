//! The blog as the documentation of your repos.
//!
//! A post names the repos it documents in its frontmatter, each with the commit it was last
//! checked against:
//!
//! ```yaml
//! repos:
//!   workspan: 1a2b3c4
//! ```
//!
//! The post is the source of truth; workspan only reads it. A post is stale for a repo once that
//! repo has user-facing commits past the recorded one, and a repo's README carries a generated
//! block linking the posts that document it.
use std::collections::BTreeMap;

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
}

#[derive(serde::Deserialize, Default)]
struct RawFrontmatter {
    title: Option<String>,
    slug: Option<String>,
    summary: Option<String>,
    published: Option<bool>,
    status: Option<String>,
    repos: Option<BTreeMap<String, serde_yaml::Value>>,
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
    })
}

/// Record `sha` for `repo` in the post's `repos:` map, touching no other frontmatter line.
/// `None` when the post has no frontmatter.
pub fn set_repo_sha(text: &str, repo: &str, sha: &str) -> Option<String> {
    let (start, end) = frontmatter_span(text)?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let entry = format!("  {repo}: {sha}");
    match (start..end).find(|&i| lines[i].trim_end() == "repos:") {
        Some(head) => {
            let block_end = (head + 1..end)
                .find(|&i| !lines[i].starts_with(' '))
                .unwrap_or(end);
            let key = format!("{repo}:");
            match (head + 1..block_end).find(|&i| lines[i].trim_start().starts_with(&key)) {
                Some(i) => lines[i] = entry,
                None => lines.insert(block_end, entry),
            }
        }
        None => {
            lines.insert(end, entry);
            lines.insert(end, "repos:".into());
        }
    }
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    Some(out)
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
