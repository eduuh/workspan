use super::GateLog;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const TERM_GRACE: Duration = Duration::from_secs(5);
const DRAIN_GRACE: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(10);
static SIGNAL: AtomicI32 = AtomicI32::new(0);
static HANDLERS: Mutex<()> = Mutex::new(());

extern "C" fn interrupted(signal: i32) {
    let _ = SIGNAL.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst);
}

pub(super) struct Signals {
    previous: [(i32, libc::sigaction); 2],
    _lock: MutexGuard<'static, ()>,
}

impl Signals {
    #[allow(
        unsafe_code,
        reason = "scoped sigaction FFI; handler only stores a signal-safe atomic"
    )]
    pub(super) fn install() -> io::Result<Self> {
        let lock = HANDLERS.lock().unwrap_or_else(|e| e.into_inner());
        SIGNAL.store(0, Ordering::SeqCst);
        // SAFETY: sigaction is initialized before use; each old action is returned by libc.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = interrupted as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            let mut old_int = std::mem::zeroed();
            let mut old_term = std::mem::zeroed();
            if libc::sigaction(libc::SIGINT, &action, &mut old_int) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::sigaction(libc::SIGTERM, &action, &mut old_term) != 0 {
                let error = io::Error::last_os_error();
                libc::sigaction(libc::SIGINT, &old_int, std::ptr::null_mut());
                return Err(error);
            }
            Ok(Self {
                previous: [(libc::SIGINT, old_int), (libc::SIGTERM, old_term)],
                _lock: lock,
            })
        }
    }

    pub(super) fn received(&self) -> Option<i32> {
        match SIGNAL.load(Ordering::SeqCst) {
            0 => None,
            signal => Some(signal),
        }
    }
}

impl Drop for Signals {
    #[allow(
        unsafe_code,
        reason = "restore only the sigaction values saved by this scoped guard"
    )]
    fn drop(&mut self) {
        for (signal, action) in &self.previous {
            // SAFETY: the saved actions remain initialized and valid throughout this call.
            unsafe { libc::sigaction(*signal, action, std::ptr::null_mut()) };
        }
    }
}

#[allow(
    unsafe_code,
    reason = "fcntl changes only a live borrowed child-pipe descriptor"
)]
fn nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: the borrow keeps the descriptor open; neither operation transfers ownership.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

struct OwnedChild {
    child: Child,
    pgid: i32,
    clean: bool,
}

impl OwnedChild {
    fn spawn(command: &mut Command) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        command
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let pgid = match i32::try_from(child.id()) {
            Ok(pid) if pid > 0 => pid,
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::other("invalid owned process group"));
            }
        };
        Ok(Self {
            child,
            pgid,
            clean: false,
        })
    }

    fn signal(&self, signal: i32) -> io::Result<()> {
        match bn_core::signal::send_signal(-self.pgid, signal) {
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            result => result,
        }
    }

    #[allow(
        unsafe_code,
        reason = "waitid observes the owned child without reaping and recycling its PGID"
    )]
    fn exited(&self) -> io::Result<bool> {
        // SAFETY: waitid writes a valid siginfo; WNOWAIT keeps the owned PID reserved.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                self.child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.si_pid() != 0)
        }
    }

    fn alive(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            // Orphan zombies may await init indefinitely, but no longer execute or hold pipes.
            if let Ok(entries) = std::fs::read_dir("/proc") {
                let mut uncertain = false;
                for entry in entries {
                    let Ok(entry) = entry else {
                        uncertain = true;
                        continue;
                    };
                    if !entry
                        .file_name()
                        .to_string_lossy()
                        .bytes()
                        .all(|b| b.is_ascii_digit())
                    {
                        continue;
                    }
                    match std::fs::read_to_string(entry.path().join("stat")) {
                        Ok(stat) => {
                            let Some((_, fields)) = stat.rsplit_once(')') else {
                                uncertain = true;
                                continue;
                            };
                            let fields: Vec<_> = fields.split_whitespace().take(3).collect();
                            if fields.len() != 3 {
                                uncertain = true;
                            } else if fields[2].parse::<i32>().ok() == Some(self.pgid)
                                && !matches!(fields[0], "Z" | "X")
                            {
                                return true;
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(_) => uncertain = true,
                    }
                }
                if !uncertain {
                    return false;
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            use bn_core::runner::CommandRunner;
            let result = bn_core::runner::RealRunner.run_with_timeout(
                "/bin/ps",
                &["-axo", "pgid=,stat="],
                Duration::from_secs(1),
            );
            if result.success {
                let mut uncertain = false;
                for line in result.stdout.lines() {
                    let mut fields = line.split_whitespace();
                    match (
                        fields.next().and_then(|s| s.parse::<i32>().ok()),
                        fields.next(),
                    ) {
                        (Some(pgid), Some(state)) if pgid == self.pgid => {
                            if !state.starts_with('Z') && !state.starts_with('X') {
                                return true;
                            }
                        }
                        (Some(_), Some(_)) => {}
                        _ => uncertain = true,
                    }
                }
                if !uncertain {
                    return false;
                }
            }
        }
        !matches!(
            bn_core::signal::send_signal(-self.pgid, 0),
            Err(error) if error.raw_os_error() == Some(libc::ESRCH)
        )
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.clean {
            return;
        }
        if self.alive() {
            let _ = self.signal(libc::SIGKILL);
        }
        while self.alive() {
            std::thread::sleep(POLL);
        }
        let _ = self.child.wait();
    }
}

pub(super) struct ProcessResult {
    pub(super) status: ExitStatus,
    pub(super) timed_out: bool,
    pub(super) cancelled: Option<i32>,
    pub(super) truncated: bool,
}

#[derive(Debug)]
pub(super) struct ProcessError {
    pub(super) error: io::Error,
    pub(super) spawn_failed: bool,
}

impl From<io::Error> for ProcessError {
    fn from(error: io::Error) -> Self {
        Self {
            error,
            spawn_failed: false,
        }
    }
}

struct Echo {
    sender: mpsc::SyncSender<(bool, Vec<u8>)>,
    worker: std::thread::JoinHandle<()>,
}

impl Echo {
    fn new() -> io::Result<Self> {
        let mut stdout = std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?);
        let mut stderr = std::fs::File::from(io::stderr().as_fd().try_clone_to_owned()?);
        let (sender, receiver) = mpsc::sync_channel::<(bool, Vec<u8>)>(64);
        let worker = std::thread::spawn(move || {
            for (to_stdout, bytes) in receiver {
                if to_stdout {
                    let _ = stdout.write_all(&bytes);
                } else {
                    let _ = stderr.write_all(&bytes);
                }
            }
        });
        Ok(Self { sender, worker })
    }

    fn finish(self, bounded: bool) {
        drop(self.sender);
        if bounded {
            let until = Instant::now() + DRAIN_GRACE;
            while !self.worker.is_finished() && Instant::now() < until {
                std::thread::sleep(POLL);
            }
        }
        if !bounded || self.worker.is_finished() {
            let _ = self.worker.join();
        }
    }
}

pub(super) fn run(
    command: &mut Command,
    stream: bool,
    log: &GateLog,
    deadline: Option<Instant>,
    signals: &Signals,
) -> Result<ProcessResult, ProcessError> {
    let mut owned = OwnedChild::spawn(command).map_err(|error| ProcessError {
        error,
        spawn_failed: true,
    })?;
    let mut stdout = owned
        .child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing stdout"))?;
    let mut stderr = owned
        .child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing stderr"))?;
    nonblocking(stdout.as_fd())?;
    nonblocking(stderr.as_fd())?;
    let echo = Echo::new()?;
    let mut pending = None;
    let mut pipes: [(&mut dyn Read, bool, bool); 2] =
        [(&mut stdout, stream, false), (&mut stderr, false, false)];
    let mut stopping = None;
    let mut killed = false;
    let mut stopped = None;
    let mut timed_out = false;
    let mut cancelled = None;
    let mut blocked = false;
    let truncated = loop {
        let exited = owned.exited()?;
        let now = Instant::now();
        let alive = !exited || owned.alive();
        let eof = pipes.iter().all(|(_, _, eof)| *eof);
        if stopping.is_none() && (alive || !eof) {
            cancelled = signals.received();
            timed_out = cancelled.is_none() && deadline.is_some_and(|end| now >= end);
            if cancelled.is_some() || timed_out {
                if alive {
                    owned.signal(cancelled.unwrap_or(libc::SIGTERM))?;
                }
                stopping = Some(now);
                pending = None;
            }
        }
        if stopping.is_some_and(|start| now.duration_since(start) >= TERM_GRACE) && !killed {
            if alive {
                owned.signal(libc::SIGKILL)?;
            }
            killed = true;
        }
        if killed
            && alive
            && !blocked
            && stopping.is_some_and(|start| now.duration_since(start) >= TERM_GRACE + DRAIN_GRACE)
        {
            let message = b"verify: blocked waiting for owned process cleanup; capacity retained\n";
            log.lock().unwrap_or_else(|e| e.into_inner()).push(message);
            let _ = echo.sender.try_send((false, message.to_vec()));
            blocked = true;
        }
        if !alive {
            let stopped = *stopped.get_or_insert(now);
            if eof || (stopping.is_some() && now.duration_since(stopped) >= DRAIN_GRACE) {
                break !eof;
            }
        }
        if let Some(chunk) = pending.take() {
            if let Err(mpsc::TrySendError::Full(chunk)) = echo.sender.try_send(chunk) {
                pending = Some(chunk);
            }
        }
        if pending.is_none() || stopping.is_some() {
            for (pipe, to_stdout, eof) in &mut pipes {
                if *eof {
                    continue;
                }
                let mut buffer = [0; 8192];
                match pipe.read(&mut buffer) {
                    Ok(0) => *eof = true,
                    Ok(n) => {
                        log.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(&buffer[..n]);
                        if stopping.is_none() {
                            let chunk = (*to_stdout, buffer[..n].to_vec());
                            if let Err(mpsc::TrySendError::Full(chunk)) =
                                echo.sender.try_send(chunk)
                            {
                                pending = Some(chunk);
                                break;
                            }
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        std::thread::sleep(POLL);
    };
    let status = owned.child.wait()?;
    owned.clean = true;
    drop(stdout);
    drop(stderr);
    echo.finish(deadline.is_some() || stopping.is_some());
    Ok(ProcessResult {
        status,
        timed_out,
        cancelled,
        truncated,
    })
}
