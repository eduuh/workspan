//! `workspan pr packet <number> [github|ado]`: the PR facts a reviewer starts from, whatever the
//! host — title, base branch, body, and the three-dot stat of the checked-out tip against that
//! base. The host defaults to the origin URL's. Read-only. Port of pr-packet.sh.

use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, PartialEq)]
enum Host {
    GitHub,
    Ado,
}

fn host_named(name: &str) -> Option<Host> {
    match name {
        "github" | "GitHub" => Some(Host::GitHub),
        "ado" | "ADO" | "Azure DevOps" => Some(Host::Ado),
        _ => None,
    }
}

fn host_of_origin(url: &str) -> Option<Host> {
    if url.contains("github.com") {
        Some(Host::GitHub)
    } else if url.contains("dev.azure.com") || url.contains("visualstudio.com") {
        Some(Host::Ado)
    } else {
        None
    }
}

/// (title, base, body) from the host's PR JSON.
fn facts(host: &Host, pr: &Value) -> (String, String, String) {
    let s = |k: &str| pr.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    match host {
        Host::GitHub => (s("title"), s("baseRefName"), s("body")),
        Host::Ado => {
            let base = s("targetRefName");
            let base = base.strip_prefix("refs/heads/").unwrap_or(&base).to_string();
            (s("title"), base, s("description"))
        }
    }
}

fn origin_url(dir: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn pr_json(host: &Host, n: &str) -> Option<Value> {
    let mut cmd = match host {
        Host::GitHub => {
            let mut c = Command::new("gh");
            c.args(["pr", "view", n, "--json", "title,body,baseRefName"]);
            c
        }
        Host::Ado => {
            let mut c = Command::new("az");
            c.args(["repos", "pr", "show", "--id", n, "--output", "json"]);
            c
        }
    };
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::inherit()).output().ok()?;
    out.status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten()
}

pub(crate) fn run(number: &str, host: Option<&str>) -> i32 {
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        eprintln!("pr-packet: PR number must be digits");
        return 2;
    }
    let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let host = match host.filter(|h| !h.is_empty() && *h != "unknown") {
        Some(name) => match host_named(name) {
            Some(h) => h,
            None => {
                eprintln!("pr-packet: unknown host '{name}'");
                return 2;
            }
        },
        None => match host_of_origin(&origin_url(&dir)) {
            Some(h) => h,
            None => {
                eprintln!("pr-packet: origin is neither GitHub nor Azure DevOps");
                return 2;
            }
        },
    };
    let Some(pr) = pr_json(&host, number) else {
        return 1;
    };
    let (title, base, body) = facts(&host, &pr);
    println!("title: {title}\nbase:  {base}\n\n{body}\n");
    println!("--- origin/{base}...HEAD");
    let stat = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["diff", "--stat", &format!("origin/{base}...HEAD")])
        .output();
    if let Ok(o) = stat {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        let lines: Vec<&str> = text.lines().collect();
        for l in &lines[lines.len().saturating_sub(40)..] {
            println!("{l}");
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn github_and_ado_facts() {
        let gh = json!({"title": "T", "body": "B", "baseRefName": "main"});
        assert_eq!(facts(&Host::GitHub, &gh), ("T".into(), "main".into(), "B".into()));
        let ado = json!({"title": "T", "description": "D", "targetRefName": "refs/heads/develop"});
        assert_eq!(facts(&Host::Ado, &ado), ("T".into(), "develop".into(), "D".into()));
    }

    #[test]
    fn the_host_comes_from_its_name_or_the_origin() {
        assert_eq!(host_named("Azure DevOps"), Some(Host::Ado));
        assert_eq!(host_named("gitlab"), None);
        assert_eq!(host_of_origin("git@github.com:o/r.git"), Some(Host::GitHub));
        assert_eq!(host_of_origin("https://o.visualstudio.com/p/_git/r"), Some(Host::Ado));
        assert_eq!(host_of_origin("https://gitlab.com/o/r"), None);
    }

    #[test]
    fn a_non_numeric_pr_is_refused() {
        assert_eq!(run("5;rm", None), 2);
    }
}
