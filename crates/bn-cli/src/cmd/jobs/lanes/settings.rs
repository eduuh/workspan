use super::{native_job_line, valid_name, BTreeMap, Execute, Lane, Value};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

impl<'a> Lane<'a> {
    pub(super) fn load(
        name: &'static str,
        execute: &'a Execute<'a>,
    ) -> Result<Option<Self>, String> {
        let home = dirs::home_dir().ok_or("no home directory")?;
        let switch = if name == "worktree-sweep" {
            "sweep"
        } else {
            name
        };
        if home.join(".bn").join(format!("{switch}.off")).is_file() {
            native_job_line(
                &format!("{name}: disabled by ~/.bn/{switch}.off"),
                name != "worktree-sweep",
            );
            return Ok(None);
        }
        let mut settings = env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .filter(|(k, _)| k == "BN" || k.starts_with("BN_"))
            .collect::<BTreeMap<_, _>>();
        if name != "worktree-sweep" {
            read_settings(
                &home.join(".config/bn").join(format!("{name}.env")),
                &mut settings,
            )?;
        }
        let mut lane = Self {
            name,
            home,
            settings,
            owner: String::new(),
            execute,
        };
        if name != "worktree-sweep" {
            let owner = lane.get(
                if name == "dep-prs" {
                    "BN_DEP_OWNER"
                } else {
                    "BN_LANE_OWNER"
                },
                "",
            );
            lane.owner = if owner.is_empty() {
                let user: Value = lane
                    .gh(&["api", "user"])
                    .map_err(|_| "gh is unavailable or not signed in")?;
                user["login"]
                    .as_str()
                    .ok_or("gh is not signed in")?
                    .to_owned()
            } else {
                owner.to_owned()
            };
            if !valid_name(&lane.owner) {
                return Err("invalid GitHub owner".into());
            }
        }
        Ok(Some(lane))
    }

    pub(super) fn path(&self) -> OsString {
        let mut paths = vec![
            self.home.join(".bin"),
            self.home.join(".bn/bin"),
            self.home.join(".local/bin"),
        ];
        if let Ok(exe) = env::current_exe() {
            if let Some(dir) = exe.parent() {
                paths.insert(0, dir.to_owned());
            }
        }
        let path = env::var_os("PATH").unwrap_or_default();
        env::join_paths(paths.into_iter().chain(env::split_paths(&path))).unwrap_or(path)
    }

    pub(super) fn get<'s>(&'s self, key: &str, default: &'s str) -> &'s str {
        self.settings
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
    }

    pub(super) fn number(&self, key: &str, default: &str) -> Result<u32, String> {
        self.get(key, default)
            .parse()
            .map_err(|_| format!("invalid {key}; skipping"))
    }

    pub(super) fn dry_run(&self) -> bool {
        self.get(
            match self.name {
                "dep-prs" => "BN_DEP_DRYRUN",
                "worktree-sweep" => "BN_SWEEP_DRYRUN",
                _ => "BN_LANE_DRYRUN",
            },
            "0",
        ) == "1"
    }

    pub(super) fn report_to(&self) -> &str {
        self.get(
            if self.name == "dep-prs" {
                "BN_DEP_REPORT_TO"
            } else {
                "BN_LANE_REPORT_TO"
            },
            "",
        )
    }
}

// Never source executable shell. An unsupported assignment must not silently turn off a
// dry-run flag or widen a repository allowlist.
fn read_settings(path: &Path, settings: &mut BTreeMap<String, String>) -> Result<(), String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let invalid = || {
            format!(
                "unsupported assignment in {}:{}; skipping",
                path.display(),
                i + 1
            )
        };
        let (key, value) = line.split_once('=').ok_or_else(invalid)?;
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || key.is_empty() {
            return Err(invalid());
        }
        let value = value.trim();
        let parsed = match value.chars().next() {
            Some(quote @ ('\'' | '"')) => {
                let (value, tail) = value[1..].split_once(quote).ok_or_else(invalid)?;
                if !(tail.trim().is_empty() || tail.trim_start().starts_with('#')) {
                    return Err(invalid());
                }
                value
            }
            _ => value.split_once(" #").map_or(value, |(s, _)| s.trim_end()),
        };
        if parsed.contains(['$', '`', ';']) {
            return Err(invalid());
        }
        settings.insert(key.to_owned(), parsed.to_owned());
    }
    Ok(())
}
