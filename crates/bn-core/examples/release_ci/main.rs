//! Release orchestration for CI only. Cargo's `--bins` discovery excludes examples.
use bn_core::release::{assets, head_sha, Bump, SemVer};
use bn_core::runner::{CommandOutput, CommandRunner, RealRunner};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let sha = env::var("GITHUB_SHA")?;
    let runner = &RealRunner;
    if env::var("GITHUB_ACTIONS")? != "true"
        || env::var("GITHUB_REF")? != "refs/heads/main"
        || !matches!(
            env::var("GITHUB_EVENT_NAME")?.as_str(),
            "push" | "workflow_dispatch"
        )
        || sha.len() != 40
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        || head_sha(runner).as_deref() != Some(&sha)
    {
        return Err("release requires the exact main checkout for this run".into());
    }
    let (tag, tagged) = next_tag(runner, &sha, env!("CARGO_PKG_VERSION"))?;
    match env::args().nth(1).as_deref() {
        Some("version") => {
            let release = !tagged || lookup(runner, &tag)?.is_none_or(|r| r.draft);
            let mut output = OpenOptions::new()
                .append(true)
                .create(true)
                .open(env::var("GITHUB_OUTPUT")?)?;
            writeln!(
                output,
                "version={}\ntag={tag}\nrelease={release}",
                &tag[1..]
            )?;
            println!("{sha}: {tag}, release={release}");
        }
        Some("publish") => {
            if env::var("TAG")? != tag {
                return Err("release tag changed since the build; rerun the gate".into());
            }
            let repo = env::var("GITHUB_REPOSITORY")?;
            let files = collect(Path::new("assets"))?;
            publish(runner, &tag, &sha, &repo, &files)?;
            let mut summary = OpenOptions::new()
                .append(true)
                .create(true)
                .open(env::var("GITHUB_STEP_SUMMARY")?)?;
            writeln!(summary, "https://github.com/{repo}/releases/tag/{tag}")?;
        }
        _ => return Err("expected version or publish".into()),
    }
    Ok(())
}

fn checked(output: CommandOutput, operation: &str) -> Result<String> {
    if !output.success {
        return Err(format!("{operation} failed: {}", output.stderr.trim()).into());
    }
    Ok(output.stdout)
}

fn tags(runner: &dyn CommandRunner) -> Result<BTreeMap<String, String>> {
    // Query origin, not a runner's cached tags. Annotated tags advertise both the
    // tag object and the peeled commit; neither lookup needs to mutate a ref.
    let refs = checked(
        runner.git(&["ls-remote", "--tags", "origin", "refs/tags/v*"]),
        "list tags",
    )?;
    let mut tags = BTreeMap::new();
    for line in refs.lines() {
        let (sha, name) = line
            .split_once("\trefs/tags/")
            .ok_or("invalid tag listing")?;
        let tag = name.strip_suffix("^{}").unwrap_or(name);
        if SemVer::parse(tag).is_none_or(|version| version.to_tag() != tag) {
            continue;
        }
        if name != tag || !tags.contains_key(tag) {
            tags.insert(tag.to_owned(), sha.to_owned());
        }
    }
    Ok(tags)
}

fn next_tag(runner: &dyn CommandRunner, sha: &str, floor: &str) -> Result<(String, bool)> {
    let rank = |v: SemVer| (v.major, v.minor, v.patch);
    let floor = SemVer::parse(floor)
        .filter(|v| v.to_tag() == format!("v{floor}"))
        .ok_or("invalid workspace version")?;
    let mut latest = SemVer::ZERO;
    let mut existing = None;
    for (tag, commit) in tags(runner)? {
        let version = SemVer::parse(&tag).ok_or("invalid release tag")?;
        if rank(version) > rank(latest) {
            latest = version;
        }
        if sha == commit && existing.replace(tag).is_some() {
            return Err("multiple release tags already point at this commit".into());
        }
    }
    if let Some(tag) = existing {
        return Ok((tag, true));
    }
    let next = if rank(floor) > rank(latest) {
        floor
    } else {
        if latest.patch == u64::MAX {
            return Err("release patch overflow".into());
        }
        latest.bump(Bump::Patch)
    };
    Ok((next.to_tag(), false))
}

struct FileAsset {
    path: String,
    digest: String,
}

type Files = BTreeMap<String, FileAsset>;

fn collect(root: &Path) -> Result<Files> {
    let manifest: toml::Value = toml::from_str(include_str!("../../../../Cargo.toml"))?;
    let mut targets: BTreeSet<String> = manifest
        .get("workspace")
        .and_then(|v| v.get("metadata"))
        .and_then(|v| v.get("dist"))
        .and_then(|v| v.get("targets"))
        .cloned()
        .ok_or("missing release targets")?
        .try_into()?;
    let mut files = Files::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        // The build pins the manifest digest in the Actions artifact name,
        // independently of the downloaded files.
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "invalid artifact name")?;
        let (target, digest) = name
            .strip_prefix("release-")
            .and_then(|name| name.rsplit_once('-'))
            .ok_or("missing target or manifest digest")?;
        if !targets.remove(target) {
            return Err(format!("duplicate or unexpected release target: {target}").into());
        }
        let dir = entry.path();
        let checksums = format!("checksums-{target}.txt");
        if !entry.file_type()?.is_dir() || !dir.join(&checksums).symlink_metadata()?.is_file() {
            return Err("invalid release artifact".into());
        }
        let mut names = assets::verify(&dir, target, digest)?;
        for package in ["workspan-config", "tmux-tools"] {
            if !names.contains(&format!("{package}-{target}.tar.xz")) {
                return Err(format!("missing {package} for {target}").into());
            }
        }
        names.push(checksums);
        for name in names {
            let path = dir.join(&name);
            let asset = FileAsset {
                digest: format!("sha256:{}", assets::sha256(File::open(&path)?)?),
                path: path.to_str().ok_or("invalid asset path")?.to_owned(),
            };
            if files.insert(name, asset).is_some() {
                return Err("duplicate release asset".into());
            }
        }
    }
    if files.is_empty() || !targets.is_empty() {
        return Err(format!("missing release builds: {targets:?}").into());
    }
    Ok(files)
}

#[derive(Deserialize)]
struct Release {
    id: u64,
    tag_name: String,
    target_commitish: String,
    draft: bool,
    assets: Vec<RemoteAsset>,
}

#[derive(Deserialize)]
struct RemoteAsset {
    name: String,
    state: String,
    digest: Option<String>,
}

fn lookup(runner: &dyn CommandRunner, tag: &str) -> Result<Option<Release>> {
    // The by-tag endpoint omits drafts. A failed lookup must never be mistaken
    // for a missing release, especially when retrying a partial upload.
    let pages = checked(
        runner.gh(&[
            "api",
            "--paginate",
            "repos/{owner}/{repo}/releases?per_page=100",
        ]),
        "list releases",
    )?;
    if pages.trim().is_empty() {
        return Err("empty response listing releases".into());
    }
    let mut found = None;
    for page in serde_json::Deserializer::from_str(&pages).into_iter::<Vec<Release>>() {
        for release in page? {
            if release.tag_name == tag && found.replace(release).is_some() {
                return Err(format!("ambiguous release for {tag}").into());
            }
        }
    }
    Ok(found)
}

fn verify(release: &Release, sha: &str, files: &Files) -> Result<()> {
    if release.target_commitish != sha || release.assets.len() != files.len() {
        return Err("release commit or asset count mismatch".into());
    }
    for (name, asset) in files {
        if !release.assets.iter().any(|a| {
            a.name == *name && a.state == "uploaded" && a.digest.as_ref() == Some(&asset.digest)
        }) {
            return Err(format!("missing, incomplete or corrupt release asset: {name}").into());
        }
    }
    Ok(())
}

fn notes(repo: &str, sha: &str, files: &Files) -> String {
    let mut body =
        format!("Built from `main` @ `{sha}` after the full CI gate passed on that commit.\n\n");
    for (name, asset) in files {
        if name.ends_with(".tar.xz") {
            body.push_str(&format!("- `{name}`\n"));
        } else {
            body.push_str(&format!("- `{name}` (`{}`)\n", asset.digest));
        }
    }
    body.push_str(&format!(
        "\nInstall or update with [install.sh](https://raw.githubusercontent.com/{repo}/main/install.sh), \
         which downloads the prebuilt binaries from `releases/latest`.\n"
    ));
    body
}

fn publish(
    runner: &dyn CommandRunner,
    tag: &str,
    sha: &str,
    repo: &str,
    files: &Files,
) -> Result<()> {
    if let Some(existing) = lookup(runner, tag)? {
        if !existing.draft {
            return verify_published(runner, &existing, sha, files);
        }
        if existing.target_commitish != sha {
            return Err(format!("refusing to replace {tag} draft for another commit").into());
        }
        let path = format!("repos/{{owner}}/{{repo}}/releases/{}", existing.id);
        checked(
            runner.gh(&["api", "-X", "DELETE", &path]),
            "remove stale draft",
        )?;
    }
    let notes = notes(repo, sha, files);
    let mut args = vec![
        "release", "create", tag, "--draft", "--target", sha, "--title", tag, "--notes", &notes,
    ];
    args.extend(files.values().map(|a| a.path.as_str()));
    checked(runner.gh(&args), "upload draft")?;

    let draft = lookup(runner, tag)?.ok_or("draft not found after upload")?;
    verify(&draft, sha, files)?;
    if !draft.draft || tags(runner)?.get(tag).is_some_and(|commit| commit != sha) {
        return Err("draft or tag changed during upload".into());
    }
    let path = format!("repos/{{owner}}/{{repo}}/releases/{}", draft.id);
    checked(
        runner.gh(&[
            "api",
            "-X",
            "PATCH",
            &path,
            "-F",
            "draft=false",
            "-f",
            "make_latest=true",
        ]),
        "publish draft",
    )?;
    let published: Release = serde_json::from_str(&checked(
        runner.gh(&["api", &path]),
        "read published release",
    )?)?;
    if published.tag_name != tag || published.id != draft.id {
        return Err("published release identity mismatch".into());
    }
    verify_published(runner, &published, sha, files)
}

fn verify_published(
    runner: &dyn CommandRunner,
    published: &Release,
    sha: &str,
    files: &Files,
) -> Result<()> {
    let tag = &published.tag_name;
    if published.draft || tags(runner)?.get(tag).map(String::as_str) != Some(sha) {
        return Err(format!("{tag} is not published at {sha}").into());
    }
    verify(published, sha, files)?;
    println!("{tag} verified at {sha} with {} assets", files.len());
    Ok(())
}
