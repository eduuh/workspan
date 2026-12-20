use super::Role;
use crate::cmd::machine::{join, settings};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Task {
    pub distro: String,
    pub user: String,
    pub sid: String,
    pub executable: String,
    pub role: Role,
}

impl Task {
    pub fn current(distro: String, role: Role) -> io::Result<Self> {
        let output = tool("whoami.exe", &["/user", "/fo", "csv", "/nh"])?;
        let sid = output
            .trim()
            .rsplit(',')
            .next()
            .unwrap_or_default()
            .trim_matches('"');
        if !sid.strip_prefix("S-1-").is_some_and(|s| {
            s.split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
        }) {
            return Err(io::Error::other(
                "cannot identify the current Windows account",
            ));
        }
        let exe = std::env::current_exe()?;
        let executable = exe
            .to_str()
            .filter(|s| {
                exe.is_absolute()
                    && !s.contains(['"', '\\', '%'])
                    && !s.chars().any(char::is_control)
            })
            .ok_or_else(|| {
                io::Error::other("unsupported Workspan executable path for Task Scheduler")
            })?;
        Ok(Self {
            distro,
            user: join::username()?,
            sid: sid.into(),
            executable: executable.into(),
            role,
        })
    }

    fn name(&self) -> String {
        format!(
            "Workspan-WSL-{}-{}-{}-{}",
            self.distro,
            self.user,
            self.sid,
            self.role.label()
        )
    }

    fn arguments(&self) -> String {
        let (prefix, flag) = match self.role {
            Role::SignIn => ("--headless wsl.exe ", ""),
            Role::Boot => ("", " --boot"),
        };
        format!(
            "{prefix}--distribution {} --user {} --cd ~ --exec \"{}\" machine wsl keeper{flag}",
            self.distro, self.user, self.executable
        )
    }

    fn xml(&self) -> String {
        let sid = &self.sid;
        let (logon, executable, triggers) = match self.role {
            Role::SignIn => (
                "InteractiveToken",
                "conhost.exe",
                format!(
                    "<LogonTrigger><UserId>{sid}</UserId></LogonTrigger>\
                 <TimeTrigger><Repetition><Interval>PT5M</Interval></Repetition>\
                 <StartBoundary>2000-01-01T00:00:00</StartBoundary></TimeTrigger>"
                ),
            ),
            Role::Boot => (
                "S4U",
                "wsl.exe",
                "<BootTrigger><Delay>PT30S</Delay></BootTrigger>".into(),
            ),
        };
        let description = self.name();
        let arguments = self
            .arguments()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!(
            r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.3" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>{description}</Description></RegistrationInfo>
  <Triggers>{triggers}</Triggers>
  <Principals><Principal id="Owner">
    <UserId>{sid}</UserId><LogonType>{logon}</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Owner"><Exec>
    <Command>%SystemRoot%\System32\{executable}</Command>
    <Arguments>{arguments}</Arguments>
    <WorkingDirectory>%SystemRoot%\System32</WorkingDirectory>
  </Exec></Actions>
</Task>"#
        )
    }

    fn owns(&self, exported: &str) -> bool {
        let field = |xml: &str, key: &str| {
            xml.split_once(&format!("<{key}>"))
                .and_then(|(_, s)| s.split_once(&format!("</{key}>")))
                .map(|(s, _)| s.replace("&quot;", "\""))
        };
        let expected = self.xml();
        exported.matches("<Exec>").count() == 1
            && ["Description", "Command", "Arguments", "UserId", "LogonType"]
                .into_iter()
                .all(|key| field(exported, key) == field(&expected, key))
    }
}

fn decode(bytes: &[u8]) -> io::Result<String> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.get(1) == Some(&0) {
        let raw = bytes.strip_prefix(&[0xff, 0xfe]).unwrap_or(bytes);
        if !raw.len().is_multiple_of(2) {
            return Err(io::Error::other("incomplete Windows response"));
        }
        let words = raw
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        return String::from_utf16(&words).map_err(io::Error::other);
    }
    Ok(String::from_utf8_lossy(bytes)
        .trim_start_matches('\u{feff}')
        .into())
}

fn tool(program: &str, args: &[&str]) -> io::Result<String> {
    let system = Path::new("/mnt/c/Windows/System32").join(program);
    let path = if program.ends_with(".exe") && system.is_file() {
        system
    } else {
        PathBuf::from(program)
    };
    let output = Command::new(path)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| io::Error::other(format!("cannot run {program}; check WSL interop: {e}")))?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{program} {} failed; check Windows task permissions",
            args[0]
        )));
    }
    decode(&output.stdout)
}

pub(super) trait Scheduler {
    fn query(&self, name: &str) -> io::Result<String>;
    fn create(&self, name: &str, xml: &str) -> io::Result<()>;
    fn start(&self, name: &str) -> io::Result<()>;
    fn delete(&self, name: &str) -> io::Result<()>;
}

pub(super) struct Windows<'a>(pub &'a Path);

impl Scheduler for Windows<'_> {
    fn query(&self, name: &str) -> io::Result<String> {
        tool("schtasks.exe", &["/Query", "/TN", name, "/XML"])
    }
    fn create(&self, name: &str, xml: &str) -> io::Result<()> {
        let mut file = tempfile::Builder::new()
            .suffix(".xml")
            .tempfile_in(self.0)?;
        file.write_all(&[0xff, 0xfe])?;
        let contents: Vec<_> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        file.write_all(&contents)?;
        file.flush()?;
        let path = file
            .path()
            .to_str()
            .ok_or_else(|| io::Error::other("invalid task XML path"))?;
        let windows = tool("wslpath", &["-w", path])?;
        // No /F on create. A failed query is not proof the task name is free.
        tool(
            "schtasks.exe",
            &["/Create", "/TN", name, "/XML", windows.trim()],
        )?;
        Ok(())
    }
    fn start(&self, name: &str) -> io::Result<()> {
        tool("schtasks.exe", &["/Run", "/TN", name]).map(drop)
    }
    fn delete(&self, name: &str) -> io::Result<()> {
        tool("schtasks.exe", &["/Delete", "/TN", name, "/F"]).map(drop)
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    task: Task,
    export: String,
}

pub(super) fn active(dir: &Path, role: Role, distro: &str, user: &str) -> io::Result<bool> {
    let path = role.receipt(dir);
    if !path.try_exists()? || !path.symlink_metadata()?.is_file() {
        return Ok(false);
    }
    let receipt: Receipt = serde_json::from_str(&settings::read(&path)?)?;
    Ok(receipt.task.role == role
        && receipt.task.distro == distro
        && receipt.task.user == user
        && receipt.task.owns(&receipt.export))
}

pub(super) struct Registration<'a> {
    pub task: Task,
    pub dir: &'a Path,
    pub scheduler: &'a dyn Scheduler,
}

impl Registration<'_> {
    pub fn registered(&self) -> io::Result<bool> {
        let path = self.task.role.receipt(self.dir);
        let xml = self.scheduler.query(&self.task.name());
        if !path.try_exists()? && !path.is_symlink() {
            if xml.is_ok() {
                return Err(io::Error::other(
                    "task exists without a Workspan receipt; refusing to manage it",
                ));
            }
            return Ok(false);
        }
        if !path.symlink_metadata()?.is_file() {
            return Err(io::Error::other("unexpected task receipt path"));
        }
        let receipt: Receipt = serde_json::from_str(&settings::read(&path)?)?;
        // Compare the scheduler's own export, not the input XML. Windows
        // normalizes the XML when it registers a task.
        if receipt.task.distro != self.task.distro
            || receipt.task.user != self.task.user
            || receipt.task.sid != self.task.sid
            || receipt.task.role != self.task.role
            || !receipt.task.owns(&receipt.export)
            || xml? != receipt.export
        {
            return Err(io::Error::other(
                "registered task changed; inspect it in Task Scheduler first",
            ));
        }
        Ok(true)
    }

    pub fn install(&self) -> io::Result<bool> {
        let name = self.task.name();
        if self.registered()? {
            if !self.task.owns(&self.scheduler.query(&name)?) {
                return Err(io::Error::other(
                    "Workspan moved; remove and install the task again",
                ));
            }
            return Ok(false);
        }
        self.scheduler.create(&name, &self.task.xml())?;
        let export = self.scheduler.query(&name)?;
        if !self.task.owns(&export) {
            return Err(io::Error::other(
                "could not verify newly registered task; inspect Task Scheduler",
            ));
        }
        let receipt = serde_json::json!({"task": &self.task,"export":export});
        settings::write(&self.task.role.receipt(self.dir), &receipt.to_string())?;
        Ok(true)
    }

    pub fn start(&self) -> io::Result<()> {
        if !self.registered()? {
            return Err(io::Error::other("keeper task not registered"));
        }
        self.scheduler.start(&self.task.name())
    }

    pub fn remove(&self) -> io::Result<bool> {
        if !self.registered()? {
            return Ok(false);
        }
        self.scheduler.delete(&self.task.name())?;
        std::fs::remove_file(self.task.role.receipt(self.dir))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Queue(RefCell<Option<String>>);

    impl Scheduler for Queue {
        fn query(&self, _: &str) -> io::Result<String> {
            self.0
                .borrow()
                .clone()
                .ok_or_else(|| io::Error::other("not registered"))
        }
        fn create(&self, _: &str, xml: &str) -> io::Result<()> {
            let bytes = std::iter::once(0xfeff)
                .chain(xml.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>();
            let exported = decode(&bytes)?.replace('\n', "\r\n");
            if self.0.borrow().is_some() {
                return Err(io::Error::other("duplicate registration"));
            }
            self.0.replace(Some(exported));
            Ok(())
        }
        fn start(&self, _: &str) -> io::Result<()> {
            Ok(())
        }
        fn delete(&self, _: &str) -> io::Result<()> {
            self.0.take();
            Ok(())
        }
    }

    fn task(role: Role) -> Task {
        Task {
            role,
            distro: "Ubuntu-24.04".into(),
            user: "alice".into(),
            sid: "S-1-5-21-1234".into(),
            executable: "/home/alice/my tools/workspan".into(),
        }
    }

    #[test]
    fn reinstallation_does_not_replace_tasks_or_remove_a_modified_action() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let scheduler = Queue::default();
        let registration = Registration {
            task: task(Role::SignIn),
            dir: dir.path(),
            scheduler: &scheduler,
        };
        assert!(registration.install().unwrap());
        assert!(!registration.install().unwrap());
        assert!(active(dir.path(), Role::SignIn, "Ubuntu-24.04", "alice").unwrap());
        assert!(!active(dir.path(), Role::Boot, "Ubuntu-24.04", "alice").unwrap());
        let original = scheduler.query("").unwrap();
        let changed = original.replace("workspan\" machine wsl keeper", "unrelated\"");
        scheduler.0.replace(Some(changed.clone()));
        assert!(registration.remove().is_err());
        assert_eq!(scheduler.query("").unwrap(), changed);
        scheduler.0.replace(Some(original));
        assert!(registration.remove().unwrap());
        assert!(!registration.registered().unwrap());
    }

    #[test]
    fn boot_is_separate_from_recurring_interactive_sign_in() {
        let logon = task(Role::SignIn).xml();
        let boot = task(Role::Boot).xml();
        assert!(logon.contains("<LogonTrigger>") && logon.contains("<Interval>PT5M</Interval>"));
        assert!(!logon.contains("S4U") && !logon.contains("--boot"));
        assert!(boot.contains("<LogonType>S4U</LogonType>") && boot.contains("<BootTrigger>"));
        assert!(!boot.contains("<LogonTrigger>"));
        assert!(boot.contains("--exec \"/home/alice/my tools/workspan\" machine wsl keeper --boot"));
    }
}
