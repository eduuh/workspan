//! Read tmux-resurrect's `last` and pane archive without changing either.
use super::*;
use std::fs;
use std::path::Path;
use std::process::Command;

fn directory() -> Result<PathBuf> {
    let home = pane::home()?;
    let configured = pane::option("@resurrect-dir")?;
    if !configured.is_empty() {
        let dir = configured.replace("$HOME", &home.to_string_lossy());
        return Ok(match dir.strip_prefix("~/") {
            Some(path) => home.join(path),
            None => dir.into(),
        });
    }
    let old = home.join(".tmux/resurrect");
    if old.is_dir() {
        return Ok(old);
    }
    Ok(std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("tmux/resurrect"))
}

pub(super) fn read() -> Result<Option<Layout>> {
    let dir = directory()?;
    let last = dir.join("last");
    if !last.try_exists()? {
        return Ok(None);
    }
    let mut layout = parse(&fs::read_to_string(last)?)?;
    let archive = dir.join("pane_contents.tar.gz");
    if history_mode()?.is_some() && archive.is_file() {
        // A missing pane is normal, but a corrupt archive must not silently
        // produce a partial recovery followed by a fresh automatic save.
        let listing = Command::new("tar")
            .env_remove("TAR_OPTIONS")
            .arg("-tzf")
            .arg(&archive)
            .output()
            .context("list legacy tmux pane archive")?;
        ensure!(listing.status.success(), "invalid legacy tmux pane archive");
        let names = String::from_utf8_lossy(&listing.stdout);
        let members = names
            .lines()
            .map(|name| (name.strip_prefix("./").unwrap_or(name), name))
            .collect::<HashMap<_, _>>();
        for (name, session) in &mut layout.sessions {
            for (index, window) in &mut session.windows {
                for (number, pane) in &mut window.panes {
                    let key = format!("pane_contents/pane-{name}:{index}.{number}");
                    if let Some(member) = members.get(key.as_str()) {
                        pane.history = history(&archive, member)?;
                    }
                }
            }
        }
    }
    Ok(Some(layout))
}

fn history(archive: &Path, member: &str) -> Result<String> {
    // Ask tar for one member on stdout, never extract paths from the archive.
    let output = Command::new("tar")
        .env_remove("TAR_OPTIONS")
        .arg("-xzOf")
        .arg(archive)
        .arg(member)
        .output()
        .context("read legacy tmux pane archive")?;
    ensure!(
        output.status.success(),
        "could not read legacy tmux pane history"
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn unprefix(value: &str) -> &str {
    value.strip_prefix(':').unwrap_or(value)
}

fn parse(text: &str) -> Result<Layout> {
    let mut layout = Layout::default();
    for line in text.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        match fields.as_slice() {
            ["pane", name, index, _, _, number, title, dir, active, command, ..] => {
                let session = layout.sessions.entry((*name).into()).or_default();
                let window = session.windows.entry(index.parse()?).or_default();
                window.panes.insert(
                    number.parse()?,
                    Pane {
                        title: (*title).into(),
                        cwd: unprefix(dir).replace("\\ ", " ").into(),
                        active: *active == "1",
                        editor: editor(command),
                        ..Pane::default()
                    },
                );
            }
            ["window", name, index, window, active, flags, geometry, extra @ ..] => {
                let session = layout.sessions.entry((*name).into()).or_default();
                let index = index.parse()?;
                if *active == "1" {
                    session.active = Some(index);
                }
                if flags.contains('-') {
                    session.alternate = Some(index);
                }
                let saved = session.windows.entry(index).or_default();
                saved.name = unprefix(window).into();
                saved.layout = (*geometry).into();
                saved.zoomed = flags.contains('Z');
                saved.automatic_rename = extra.first() == Some(&"on");
            }
            ["grouped_session", name, owner, alternate, active, ..] => {
                let session = layout.sessions.entry((*name).into()).or_default();
                session.group = Some((*owner).into());
                session.active = unprefix(active).parse().ok();
                session.alternate = unprefix(alternate).parse().ok();
            }
            ["state", current, previous, ..] => {
                layout.current = (*current).into();
                layout.previous = (*previous).into();
            }
            ["pane" | "window" | "grouped_session", ..] => {
                anyhow::bail!("incomplete resurrect record")
            }
            _ => {}
        }
    }
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_groups_and_editor_state_without_serializing_process_arguments() {
        let layout = parse(concat!(
            "grouped_session\tother\trepo\t:\t:3\n",
            "pane\trepo\t3\t1\t:*\t1\tedit\t:/dir\\ with spaces\t1\tnvim\t:nvim --cmd arbitrary\n",
            "window\trepo\t3\t:my branch\t1\t:*Z\tgeometry\toff\n",
            "state\tother\trepo\n",
        ))
        .unwrap();
        let window = &layout.sessions["repo"].windows[&3];
        assert!(window.zoomed && window.name == "my branch");
        assert_eq!(window.panes[&1].cwd, Path::new("/dir with spaces"));
        assert!(matches!(window.panes[&1].editor, Some(Editor::Nvim)));
        assert_eq!(layout.sessions["other"].group.as_deref(), Some("repo"));
        assert!(!serde_json::to_string(&layout)
            .unwrap()
            .contains("arbitrary"));
    }
}
