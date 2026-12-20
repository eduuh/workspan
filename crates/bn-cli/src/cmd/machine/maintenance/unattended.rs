use bn_core::runner::{CommandOutput, CommandRunner};
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub(in crate::cmd::machine) struct Unattended;

impl CommandRunner for Unattended {
    fn run(&self, program: &str, args: &[&str]) -> CommandOutput {
        self.run_with_timeout(program, args, Duration::from_secs(30))
    }

    fn run_with_timeout(&self, program: &str, args: &[&str], timeout: Duration) -> CommandOutput {
        let mut command = Command::new(program);
        command.args(args);
        capture(command, None, timeout).unwrap_or_default()
    }
}

fn drain(reader: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader.take(1_048_577).read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 {
        return Err(io::Error::other("unexpectedly large tool response"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// A watchdog pane has a terminal even though nobody is watching. Refuse
// interactive fallbacks explicitly, and never surface raw tool diagnostics.
pub(in crate::cmd::machine) fn capture(
    mut command: Command,
    input: Option<&str>,
    timeout: Duration,
) -> io::Result<CommandOutput> {
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("GCM_INTERACTIVE", "never")
        .env("GH_PROMPT_DISABLED", "1")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing stderr"))?;
    let out = thread::spawn(move || drain(stdout));
    let err = thread::spawn(move || drain(stderr));
    let deadline = Instant::now() + timeout;
    let result = (|| {
        if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(data.as_bytes())?;
        }
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "unattended command timed out",
        ))
    })();
    if result.is_err() {
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(child.id()) {
            let _ = bn_core::signal::send_signal(-pid, bn_core::signal::signal_kill());
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    let status = result?;
    while !out.is_finished() || !err.is_finished() {
        if Instant::now() >= deadline {
            return Err(io::Error::other("command output did not close"));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(CommandOutput {
        success: status.success(),
        stdout: out
            .join()
            .map_err(|_| io::Error::other("stdout reader failed"))??,
        stderr: err
            .join()
            .map_err(|_| io::Error::other("stderr reader failed"))??,
    })
}
