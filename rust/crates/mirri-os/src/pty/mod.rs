//! PTY terminal abstraction — cross-platform pseudo-terminal management.
//!
//! This module provides a clean async-friendly API over the platform PTY
//! backends (`platform`): `libc::openpty` + a pre-exec session setup on
//! Unix, ConPTY (`CreatePseudoConsole`) on Windows.  The backend readers
//! are blocking, so we spawn a dedicated OS thread to drain output and
//! forward it through a [`tokio::sync::mpsc`] channel.  This keeps the PTY
//! surface simple for the higher-level
//! [`TerminalPool`](../../mirri_core/terminal_pool/struct.TerminalPool.html)
//! which lives entirely in async space.
//!
//! ## Lifecycle
//!
//! 1. [`PtyTerminal::spawn`] creates a PTY pair, starts the child process, and
//!    spawns a reader thread.
//! 2. [`PtyTerminal::write`] sends data to the child's stdin (via the PTY
//!    master writer).
//! 3. [`PtyTerminal::next_event`] returns the next [`PtyEvent`] (output data
//!    or process exit).
//! 4. [`PtyTerminal::resize`] updates the terminal window size.
//! 5. [`PtyTerminal::kill`] terminates the child process.
//! 6. [`PtyTerminal::is_alive`] checks whether the child is still running.
//!
//! ## Provenance
//!
//! The spawn/exit semantics (session leader + controlling tty, `EIO` as
//! reader EOF, signal-death → exit code 1, kill idempotency, inherited-fd
//! hygiene, ConPTY flags, the Windows kill exit code 127) are ported from
//! `portable-pty` 0.9.0 (MIT, © wez) — see
//! `docs/specs/rust-core-design/plans/2026-11-28-warning-debt-cleanup.md`
//! (B2 convergence, PtyProvider).
//!
//! Two deliberate deltas over portable-pty, both recorded here as the
//! change record:
//!
//! - **`kill` sends SIGKILL, not SIGHUP.** The old signal let a shell
//!   sitting in a foreground command ignore the kill until that command
//!   ended — "close terminal" looked like a no-op. SIGKILL makes `kill`
//!   mean "stop now"; the kernel still SIGHUPs the foreground process
//!   group when the master closes, so stragglers get the graceful signal.
//!   (An earlier draft of this swap used SIGKILL silently; the delta is
//!   called out here and in the release notes because it is observable.)
//! - **Static ConPTY linking** (Windows 10 October 2018 baseline) instead
//!   of portable-pty's runtime probing of kernel32 exports.

use std::collections::VecDeque;
use std::future::Future;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tracing::{debug, warn};

#[cfg(unix)]
#[path = "unix.rs"]
mod unix;
#[cfg(windows)]
#[path = "windows.rs"]
mod windows;

mod platform {
    #[cfg(unix)]
    pub(crate) use super::unix::*;
    #[cfg(windows)]
    pub(crate) use super::windows::*;
}

/// Configuration for spawning a PTY child process.
#[derive(Debug, Clone)]
pub struct PtyConfig {
    /// Shell program path (e.g. `"/bin/bash"`, `"/bin/cat"`).
    pub program: String,
    /// Extra arguments passed to the program.
    pub args: Vec<String>,
    /// Working directory for the child process.
    pub cwd: PathBuf,
    /// Additional environment variables merged on top of the parent process
    /// environment.
    pub env: Vec<(String, String)>,
    /// Initial column count.
    pub cols: u16,
    /// Initial row count.
    pub rows: u16,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            program: "/bin/sh".to_string(),
            args: Vec::new(),
            cwd: PathBuf::from("."),
            env: Vec::new(),
            cols: 80,
            rows: 24,
        }
    }
}

/// Events emitted by a [`PtyTerminal`].
#[derive(Debug, Clone)]
pub enum PtyEvent {
    /// Output data from the terminal (may contain ANSI escape codes).
    Data { bytes: Vec<u8> },
    /// The child process has exited.
    Exit { code: Option<i32> },
}

/// Everything a platform backend hands back after a spawn: the master
/// handle (resize / size queries), the reader and writer ends, the child
/// handle (owned by the reader thread), and an independent kill handle.
pub(crate) struct SpawnedPty {
    pub(crate) master: platform::MasterHandle,
    pub(crate) reader: Box<dyn Read + Send>,
    pub(crate) writer: Box<dyn Write + Send>,
    pub(crate) child: Arc<Mutex<platform::ChildHandle>>,
    pub(crate) killer: platform::Killer,
    /// The child's process id. Used by the Windows tree-kill fallback.
    pub(crate) child_pid: Option<u32>,
}

/// A running PTY terminal session.
///
/// Holds the master end of the PTY, a killer handle for the child process,
/// and a channel receiver for events.  The reader thread runs in the
/// background and forwards output data and exit events through the channel.
///
/// The real child process handle is moved into the reader thread (which is
/// responsible for `wait`-ing on it).  A separate kill handle — cloned from
/// the child's process handle / pid — is kept here for thread-safe
/// termination.
pub struct PtyTerminal {
    /// The PTY master — used for resizing and size queries.
    master: Mutex<platform::MasterHandle>,
    /// A separate killer handle. Allows killing without interfering with
    /// the reader thread's `wait`.
    killer: Mutex<platform::Killer>,
    /// Receiver for events from the reader thread.
    event_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<PtyEvent>>,
    /// Flag set when the child has exited.
    exited: Arc<AtomicBool>,
    /// The writer handle — cached behind a `Mutex`.
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    /// The child's process id, captured at spawn before the child handle
    /// moved into the reader thread. Used by the Windows tree-kill fallback.
    #[cfg_attr(not(windows), allow(dead_code))]
    child_pid: Option<u32>,
    /// Windows: the kill-on-close Job Object holding the child's whole
    /// process tree (#189). `None` when assignment failed (kill then falls
    /// back to the toolhelp32 tree walk).
    #[cfg(windows)]
    job: Mutex<Option<crate::win::JobHandle>>,
}

/// Whether a kill error means "the process is already gone" rather than
/// "termination could not be delivered".
///
/// - Unix (`libc::kill`): ESRCH — the target pid no longer exists.
/// - Windows (`TerminateProcess`): ERROR_ACCESS_DENIED is what a
///   terminated-but-unreaped handle reports (exit code already set,
///   termination permission lost); ERROR_INVALID_PARAMETER covers an
///   invalid/closed handle.
fn is_already_gone(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(nix::libc::ESRCH)
    }
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_INVALID_PARAMETER: i32 = 87;
        let gone = matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED) | Some(ERROR_INVALID_PARAMETER)
        );
        // Leave a trace: ACCESS_DENIED can also mean a live process we lack
        // permission for, not only an exited one — worth grepping logs when
        // a kill is suspected of silently no-op-ing.
        tracing::debug!(error = %error, already_gone = gone, "kill reported already-gone");
        gone
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

impl PtyTerminal {
    /// Create and start a PTY process.
    ///
    /// This opens a new PTY pair, spawns the child process on the slave
    /// side (see the `platform` module for the per-OS machinery), and starts a
    /// background reader thread that forwards output and exit events
    /// through a channel.
    pub fn spawn(config: &PtyConfig) -> Result<Self> {
        let spawned = platform::spawn(config).context("failed to open PTY pair")?;

        // Windows: wrap the child in a kill-on-close Job Object so the whole
        // process tree dies with the terminal (#189). Failure is non-fatal —
        // kill() falls back to the toolhelp32 tree walk.
        #[cfg(windows)]
        let job = spawned
            .child_pid
            .and_then(|pid| match crate::win::JobHandle::assign(pid) {
                Ok(job) => Some(job),
                Err(error) => {
                    warn!(
                        pid,
                        %error,
                        "failed to assign PTY child to a kill-on-close job; falling back to tree kill"
                    );
                    None
                }
            });

        let (event_tx, event_rx) = mpsc::unbounded_channel::<PtyEvent>();
        let exited = Arc::new(AtomicBool::new(false));
        let child_for_exit = Arc::clone(&spawned.child);
        let exited_clone = Arc::clone(&exited);
        let event_tx_clone = event_tx.clone();

        // Spawn a dedicated OS thread for the blocking reader.
        // We use std::thread (not tokio::task::spawn_blocking) because the
        // reader loop runs for the entire lifetime of the PTY and we don't
        // want to hold a blocking task slot in the tokio runtime.
        std::thread::Builder::new()
            .name("pty-reader".to_string())
            .spawn(move || {
                Self::reader_loop(spawned.reader, event_tx_clone, child_for_exit, exited_clone);
            })
            .context("failed to spawn PTY reader thread")?;

        Ok(Self {
            master: Mutex::new(spawned.master),
            killer: Mutex::new(spawned.killer),
            event_rx: tokio::sync::Mutex::new(event_rx),
            exited,
            writer: Mutex::new(Some(spawned.writer)),
            child_pid: spawned.child_pid,
            #[cfg(windows)]
            job: Mutex::new(job),
        })
    }

    /// The reader thread loop — reads output data in a blocking fashion and
    /// forwards it through the channel.  When the reader hits EOF (child
    /// exited), it waits for the child and sends an `Exit` event.
    fn reader_loop(
        mut reader: Box<dyn Read + Send>,
        event_tx: mpsc::UnboundedSender<PtyEvent>,
        child: Arc<Mutex<platform::ChildHandle>>,
        exited: Arc<AtomicBool>,
    ) {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    // EOF — child has closed its end.
                    break;
                }
                Ok(n) => {
                    let data = buf[..n].to_vec();
                    if event_tx.send(PtyEvent::Data { bytes: data }).is_err() {
                        // Receiver dropped — terminal pool is shutting down.
                        break;
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    // Retry on EINTR.
                    continue;
                }
                Err(e) => {
                    warn!("PTY reader error: {e}");
                    break;
                }
            }
        }

        // Reader hit EOF — wait for the child to exit and report the code.
        let exit_code = match child.lock() {
            Ok(mut guard) => guard.wait(),
            Err(e) => {
                warn!("PTY child mutex poisoned: {e}");
                return;
            }
        };

        exited.store(true, Ordering::SeqCst);
        let _ = event_tx.send(PtyEvent::Exit { code: exit_code });
    }

    /// Write data to the PTY's stdin (master writer).
    ///
    /// Returns an error if the writer has been taken or the write fails.
    pub fn write(&self, data: &[u8]) -> Result<()> {
        let mut writer_guard = self
            .writer
            .lock()
            .map_err(|e| anyhow::anyhow!("writer lock poisoned: {e}"))?;
        let writer = writer_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("PTY writer already taken"))?;
        writer.write_all(data).context("failed to write to PTY")?;
        writer.flush().context("failed to flush PTY writer")
    }

    /// Resize the terminal window.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let master = self
            .master
            .lock()
            .map_err(|e| anyhow::anyhow!("master lock poisoned: {e}"))?;
        master.resize(cols, rows).context("failed to resize PTY")
    }

    /// Get the current window size as known by the kernel (Unix) or as last
    /// commanded (Windows — ConPTY has no query API).
    pub fn get_size(&self) -> Result<(u16, u16)> {
        let master = self
            .master
            .lock()
            .map_err(|e| anyhow::anyhow!("master lock poisoned: {e}"))?;
        let size = master.get_size().context("failed to get PTY size")?;
        Ok(size)
    }

    /// Receive the next event (output data or exit), or `None` if the channel
    /// has been closed (all senders dropped, which happens when the reader
    /// thread exits).
    ///
    /// This is an async method because it awaits the underlying
    /// [`mpsc::UnboundedReceiver`].
    pub async fn next_event(&self) -> Option<PtyEvent> {
        let mut rx = self.event_rx.lock().await;
        rx.recv().await
    }

    /// Try to receive an event without blocking.
    ///
    /// Returns `Some(event)` if an event is available, `None` otherwise.
    pub fn try_next_event(&self) -> Option<PtyEvent> {
        self.event_rx
            .try_lock()
            .ok()
            .and_then(|mut rx| rx.try_recv().ok())
    }

    /// Drain all pending events that are immediately available.
    ///
    /// Returns an empty vector if no events are buffered.
    pub async fn drain_events(&self) -> Vec<PtyEvent> {
        let mut events = VecDeque::new();
        let mut rx = self.event_rx.lock().await;
        while let Ok(event) = rx.try_recv() {
            events.push_back(event);
        }
        events.into()
    }

    /// Kill the PTY child process (and, on Windows, its whole process tree).
    ///
    /// Idempotent: once the child has exited (the reader thread's `exited`
    /// flag is set) this returns `Ok(())` without touching the OS. A kill
    /// error that merely indicates the process already exited ("no such
    /// process") is also treated as success — the goal is "not running", not
    /// "a signal was delivered". Only a failure to deliver termination to a
    /// live process is an error.
    ///
    /// On Windows the kill-on-close Job Object assigned at spawn is
    /// terminated (covering grandchildren); without a job, the toolhelp32
    /// tree-kill fallback runs. On Unix the direct child is signalled.
    pub fn kill(&self) -> Result<()> {
        if !self.is_alive() {
            return Ok(());
        }

        #[cfg(windows)]
        {
            // The job is the primary mechanism: one terminate covers the
            // child and every descendant still assigned to it.
            let job_guard = self
                .job
                .lock()
                .map_err(|e| anyhow::anyhow!("job lock poisoned: {e}"))?;
            if let Some(job) = job_guard.as_ref() {
                return job
                    .terminate()
                    .context("failed to terminate PTY job object");
            }
            drop(job_guard);

            // Fallback: enumerate and terminate the tree by pid.
            if let Some(pid) = self.child_pid {
                crate::win::kill_process_tree(pid);
                return Ok(());
            }
        }

        let killer = self
            .killer
            .lock()
            .map_err(|e| anyhow::anyhow!("killer lock poisoned: {e}"))?;
        match killer.kill() {
            Ok(()) => Ok(()),
            // The child exited between the liveness check and the signal —
            // the goal ("not running") is already met. Unix reports this as
            // ESRCH ("no such process") and Windows as ERROR_ACCESS_DENIED
            // on a dead handle.
            Err(e) if is_already_gone(&e) => Ok(()),
            Err(e) => Err(e).context("failed to kill PTY child process"),
        }
    }

    /// Check whether the child process is still running.
    ///
    /// This uses an atomic flag set by the reader thread when it observes
    /// exit.  It is not a real `waitpid` poll — once the flag is set it stays
    /// set.
    pub fn is_alive(&self) -> bool {
        !self.exited.load(Ordering::SeqCst)
    }
}

impl Drop for PtyTerminal {
    fn drop(&mut self) {
        // Best-effort kill on drop to avoid orphaned processes.
        if self.is_alive()
            && let Err(e) = self.kill()
        {
            debug!("Best-effort kill during PtyTerminal drop failed: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Provider / session traits (zero-IO T13c-3)
// ---------------------------------------------------------------------------

/// A boxed, `Send` future as returned by the dyn-compatible
/// [`PtySession::next_event`].
///
/// [`PtyTerminal::next_event`] itself is an `async fn` (RPITIT), which is not
/// dyn-compatible; this erased return type lets sessions be injected as
/// `Arc<dyn PtySession>` (the same pattern `DynOsProcess` uses for
/// [`crate::process::OsProcess`]).
pub type DynPtyFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A running PTY session behind an object-safe trait.
///
/// The surface is the minimal set the engine's
/// [`TerminalPool`](../../mirri_core/terminal_pool/struct.TerminalPool.html)
/// consumes: event consumption, stdin writes, resize, and kill. Implementors
/// must be `Send + Sync` so a session can be shared between the pool's event
/// task and its callers.
pub trait PtySession: Send + Sync {
    /// Receive the next [`PtyEvent`] (output data or exit), or `None` once the
    /// event channel has closed.
    fn next_event(&self) -> DynPtyFuture<'_, Option<PtyEvent>>;

    /// Write data to the PTY's stdin (the master writer).
    fn write(&self, data: &[u8]) -> Result<()>;

    /// Resize the terminal window.
    fn resize(&self, cols: u16, rows: u16) -> Result<()>;

    /// Kill the PTY child process.
    fn kill(&self) -> Result<()>;
}

impl PtySession for PtyTerminal {
    fn next_event(&self) -> DynPtyFuture<'_, Option<PtyEvent>> {
        Box::pin(PtyTerminal::next_event(self))
    }

    fn write(&self, data: &[u8]) -> Result<()> {
        PtyTerminal::write(self, data)
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        PtyTerminal::resize(self, cols, rows)
    }

    fn kill(&self) -> Result<()> {
        PtyTerminal::kill(self)
    }
}

/// Provider that spawns PTY sessions.
///
/// The engine's terminal pool is injected with an `Arc<dyn PtyProvider>` so
/// PTY creation can be faked in tests (zero-IO T13c-3). [`LocalPty`] is the
/// production implementation wrapping [`PtyTerminal::spawn`].
pub trait PtyProvider: Send + Sync {
    /// Create and start a PTY session for the given config.
    fn spawn(&self, config: &PtyConfig) -> Result<Arc<dyn PtySession>>;
}

/// [`PtyProvider`] implementation backed by the host's native PTY system.
#[derive(Debug, Default)]
pub struct LocalPty;

impl LocalPty {
    /// Create a new `LocalPty`.
    pub fn new() -> Self {
        Self
    }
}

impl PtyProvider for LocalPty {
    fn spawn(&self, config: &PtyConfig) -> Result<Arc<dyn PtySession>> {
        let terminal = PtyTerminal::spawn(config)?;
        Ok(Arc::new(terminal))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn should_produce_output_and_exit_when_spawning_echo_program() {
        // Use /bin/echo as a simple program that writes output and exits.
        let config = PtyConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello-pty".to_string()],
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };

        let pty = PtyTerminal::spawn(&config).expect("failed to spawn PTY");

        // Collect events until we see an Exit.
        let mut got_data = false;
        let mut exit_code = None;
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);

        loop {
            tokio::select! {
                event = pty.next_event() => {
                    match event {
                        Some(PtyEvent::Data { bytes }) => {
                            let text = String::from_utf8_lossy(&bytes);
                            if text.contains("hello-pty") {
                                got_data = true;
                            }
                        }
                        Some(PtyEvent::Exit { code }) => {
                            exit_code = code;
                            break;
                        }
                        None => break,
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    panic!("timed out waiting for PTY events");
                }
            }
        }

        assert!(
            got_data,
            "should have received output containing 'hello-pty'"
        );
        assert_eq!(exit_code, Some(0), "echo should exit with code 0");
        assert!(!pty.is_alive(), "PTY should report not alive after exit");
    }

    #[tokio::test]
    async fn should_echo_output_when_writing_to_cat_program() {
        // Use /bin/cat which echoes stdin to stdout.
        let config = PtyConfig {
            program: "/bin/cat".to_string(),
            args: Vec::new(),
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };

        let pty = PtyTerminal::spawn(&config).expect("failed to spawn PTY");

        // Write data to the PTY.
        pty.write(b"test-input\n").expect("failed to write to PTY");

        // Collect events — cat should echo the data back.
        let mut received = String::new();
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(3);

        loop {
            tokio::select! {
                event = pty.next_event() => {
                    match event {
                        Some(PtyEvent::Data { bytes }) => {
                            received.push_str(&String::from_utf8_lossy(&bytes));
                            if received.contains("test-input") {
                                break;
                            }
                        }
                        Some(PtyEvent::Exit { .. }) | None => break,
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    panic!("timed out waiting for cat echo");
                }
            }
        }

        assert!(
            received.contains("test-input"),
            "cat should have echoed 'test-input', got: {received}"
        );

        // Kill cat to clean up.
        pty.kill().expect("failed to kill cat");
    }

    #[test]
    fn should_have_sensible_defaults_when_constructing_default_pty_config() {
        let config = PtyConfig::default();
        assert_eq!(config.program, "/bin/sh");
        assert_eq!(config.cols, 80);
        assert_eq!(config.rows, 24);
        assert!(config.args.is_empty());
    }

    /// Given a PTY child that already exited, when kill is called after the
    /// exit, then it returns Ok (idempotent — the old code surfaced the
    /// "no such process" error all the way to the RPC, #189).
    // Hardcodes /bin/echo and /tmp — Unix-only.
    #[cfg(unix)]
    #[tokio::test]
    async fn should_return_ok_when_killing_an_already_exited_pty_child() {
        let config = PtyConfig {
            program: "/bin/echo".to_string(),
            args: vec!["bye".to_string()],
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };
        let pty = PtyTerminal::spawn(&config).expect("failed to spawn PTY");

        // Drain events until the Exit arrives so `exited` is set.
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
        loop {
            tokio::select! {
                event = pty.next_event() => {
                    if matches!(event, Some(PtyEvent::Exit { .. }) | None) {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    panic!("timed out waiting for PTY exit");
                }
            }
        }
        assert!(!pty.is_alive(), "the child must have exited");

        pty.kill()
            .expect("kill after exit must be Ok, not an error");
    }

    /// Given a PTY child that already exited, when kill is called twice in a
    /// row, then both calls return Ok (idempotency holds across repeated
    /// kills — the terminal pool kills on drop as well as on request).
    // Hardcodes /bin/echo and /tmp — Unix-only.
    #[cfg(unix)]
    #[tokio::test]
    async fn should_return_ok_when_kill_is_called_twice_after_exit() {
        let config = PtyConfig {
            program: "/bin/echo".to_string(),
            args: Vec::new(),
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };
        let pty = PtyTerminal::spawn(&config).expect("failed to spawn PTY");

        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
        loop {
            tokio::select! {
                event = pty.next_event() => {
                    if matches!(event, Some(PtyEvent::Exit { .. }) | None) {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    panic!("timed out waiting for PTY exit");
                }
            }
        }

        pty.kill().expect("first kill after exit must be Ok");
        pty.kill().expect("second kill after exit must be Ok");
    }

    #[tokio::test]
    async fn should_not_error_when_resizing_pty() {
        let config = PtyConfig {
            program: "/bin/cat".to_string(),
            args: Vec::new(),
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };

        let pty = PtyTerminal::spawn(&config).expect("failed to spawn PTY");

        // Resize should succeed.
        pty.resize(120, 40).expect("resize should succeed");

        let (cols, rows) = pty.get_size().expect("get_size should succeed");
        assert_eq!(cols, 120);
        assert_eq!(rows, 40);

        pty.kill().expect("failed to kill cat");
    }

    /// Given a `LocalPty` provider, when spawning a short-lived program
    /// through the `Arc<dyn PtySession>` trait object, then events flow
    /// through the erased surface exactly as through the concrete type
    /// (zero-IO T13c-3).
    #[tokio::test]
    async fn should_stream_events_through_the_session_trait_when_spawned_via_provider() {
        let provider = LocalPty::new();
        let config = PtyConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello-provider".to_string()],
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };

        let session: Arc<dyn PtySession> = provider
            .spawn(&config)
            .expect("LocalPty::spawn should succeed");

        // The trait object must be usable from a spawned task (Send + Sync).
        let session_for_task = Arc::clone(&session);
        let task = tokio::spawn(async move {
            let mut received = String::new();
            let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
            loop {
                tokio::select! {
                    event = session_for_task.next_event() => match event {
                        Some(PtyEvent::Data { bytes }) => {
                            received.push_str(&String::from_utf8_lossy(&bytes));
                        }
                        Some(PtyEvent::Exit { code }) => return (received, code),
                        None => return (received, None),
                    },
                    _ = tokio::time::sleep_until(deadline) => panic!("timed out on trait events"),
                }
            }
        });
        let (received, code) = task.await.expect("task should finish");

        assert!(
            received.contains("hello-provider"),
            "trait-object events should carry the program output, got: {received}"
        );
        assert_eq!(code, Some(0), "echo should exit 0 through the trait");
    }

    /// Given a session spawned via the provider, when writing and resizing
    /// through the trait object, then both delegate to the concrete PTY.
    #[test]
    fn should_delegate_write_resize_and_kill_through_the_session_trait() {
        let provider = LocalPty::new();
        let config = PtyConfig {
            program: "/bin/cat".to_string(),
            args: Vec::new(),
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };

        let session: Arc<dyn PtySession> = provider
            .spawn(&config)
            .expect("LocalPty::spawn should succeed");

        session
            .write(b"probe\n")
            .expect("trait write should succeed");
        session
            .resize(100, 30)
            .expect("trait resize should succeed");
        session.kill().expect("trait kill should succeed");
    }

    /// Given a spawned PTY child, when it lists its own open fds, then no fd
    /// above stdio is open — the PTY master/slave and unrelated parent
    /// handles must not leak into the child. Locks the fd-inheritance fix
    /// (CLOEXEC on the pty pair + the pre-exec fd sweep); before the fix
    /// the child held the master and a parent socket.
    // Hardcodes /bin/sh and /dev/fd — Unix-only.
    #[cfg(unix)]
    #[tokio::test]
    async fn should_not_leak_inherited_fds_into_the_pty_child() {
        let config = PtyConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "echo RESULT:$(ls /dev/fd | sort -n | tail -1)".to_string(),
            ],
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            env: Vec::new(),
        };
        let pty = PtyTerminal::spawn(&config).expect("failed to spawn PTY");

        let mut received = String::new();
        let mut exit_code = None;
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
        loop {
            tokio::select! {
                event = pty.next_event() => {
                    match event {
                        Some(PtyEvent::Data { bytes }) => {
                            received.push_str(&String::from_utf8_lossy(&bytes));
                        }
                        Some(PtyEvent::Exit { code }) => {
                            exit_code = code;
                            break;
                        }
                        None => break,
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    panic!("timed out waiting for the fd probe output");
                }
            }
        }
        assert_eq!(
            exit_code,
            Some(0),
            "the fd probe should exit cleanly, got: {received}"
        );
        let captured = received
            .lines()
            .find_map(|line| line.strip_prefix("RESULT:"))
            .unwrap_or_else(|| panic!("probe output missing RESULT:, got: {received}"));
        let max_fd: u32 = captured
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("RESULT: value not a number, got: {received}"));
        // The probe shell starts with stdio only (the pre-exec sweep
        // guarantees that), so every fd it shows is self-created: 3 and 4
        // are `ls`'s own handles (its dirfd and one internal fd — calibrated
        // against a plain-shell baseline). Anything higher would be an
        // inherited leak like the pre-fix master/parent-socket fds (9, 10,
        // 27 in the reproducing probe).
        assert!(
            max_fd <= 4,
            "the child must not inherit fds above stdio plus ls's own two, max fd was {max_fd}"
        );
    }
}
