//! Unix PTY backend — `libc::openpty` + `std::process::Command` with a
//! pre-exec session setup.
//!
//! The spawn shape (openpty, slave as the child's stdio, `setsid` +
//! `TIOCSCTTY` in `pre_exec`, signal-disposition reset) is ported from
//! `portable-pty` 0.9.0's `src/unix.rs` (MIT, © wez) with the
//! `filedescriptor` plumbing replaced by `std::os::fd` types — the crate
//! this module replaces. See `docs/specs/rust-core-design/plans/
//! 2026-11-28-warning-debt-cleanup.md` (B2 convergence, PtyProvider).

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;

use super::{PtyConfig, SpawnedPty};

/// The PTY master handle — kept for size ioctls after the reader/writer
/// dups have been handed out.
pub(crate) struct MasterHandle(OwnedFd);

impl MasterHandle {
    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let size = nix::libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `master` is an open PTY master fd and `size` outlives the call.
        if unsafe { libc_ioctl_tiocswinsz(self.0.as_raw_fd(), &size) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn get_size(&self) -> io::Result<(u16, u16)> {
        let mut size: nix::libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `master` is an open PTY master fd; the winsize outlives the call.
        if unsafe { libc_ioctl_tiocgwinsz(self.0.as_raw_fd(), &mut size) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok((size.ws_col, size.ws_row))
    }
}

/// Thin wrappers so the two ioctls read declaratively at the call sites.
unsafe fn libc_ioctl_tiocswinsz(fd: i32, size: *const nix::libc::winsize) -> i32 {
    unsafe { nix::libc::ioctl(fd, nix::libc::TIOCSWINSZ as _, size) }
}

unsafe fn libc_ioctl_tiocgwinsz(fd: i32, size: *mut nix::libc::winsize) -> i32 {
    unsafe { nix::libc::ioctl(fd, nix::libc::TIOCGWINSZ as _, size) }
}

/// Thread-safe kill handle — just the child's pid (the `Child` itself is
/// owned by the reader thread; a pid never invalidates).
///
/// `kill` sends **SIGKILL**, not portable-pty's SIGHUP: the old signal let
/// a shell sitting in a foreground command ignore the kill until that
/// command ended (its trap ran late, so "close terminal" looked like a
/// no-op). SIGKILL makes `kill` mean "stop now"; the pty master closing
/// afterwards still SIGHUPs the foreground process group through the
/// kernel, so stragglers get the graceful signal.
pub(crate) struct Killer(nix::unistd::Pid);

impl Killer {
    pub(crate) fn kill(&self) -> io::Result<()> {
        nix::sys::signal::kill(self.0, nix::sys::signal::Signal::SIGKILL)
            .map_err(|errno| io::Error::from_raw_os_error(errno as i32))
    }
}

/// The child handle owned by the reader thread: `wait` maps the raw
/// `ExitStatus` to the wire code with portable-pty parity — exited → the
/// exit code, signal death → `1`.
pub(crate) struct ChildHandle(Child);

impl ChildHandle {
    pub(crate) fn wait(&mut self) -> Option<i32> {
        match self.0.wait() {
            // Parity with portable-pty's `From<std::process::ExitStatus>`:
            // `code().unwrap_or(1)` — a signalled child reports code 1.
            Ok(status) => Some(status.code().unwrap_or(1)),
            Err(error) => {
                tracing::warn!("PTY child wait error: {error}");
                None
            }
        }
    }
}

/// A reader that treats `EIO` as EOF — the slave side closing reports
/// `EIO` on Linux reads of the master (portable-pty's `PtyFd` semantic,
/// kept so the reader loop ends on a clean EOF break instead of an error).
struct EioAsEofReader(File);

impl Read for EioAsEofReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(ref error) if error.raw_os_error() == Some(nix::libc::EIO) => Ok(0),
            other => other,
        }
    }
}

/// Mark an fd close-on-exec so a later `exec` (or anything the child
/// spawns) can never inherit it. `nix::pty::openpty` does not do this for
/// us on macOS, and an inherited master fd would keep the PTY alive past
/// the terminal and change its EOF semantics.
fn set_cloexec(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: plain fcntl on our own open fd.
    unsafe {
        let flags = nix::libc::fcntl(fd.as_raw_fd(), nix::libc::F_GETFD);
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if nix::libc::fcntl(
            fd.as_raw_fd(),
            nix::libc::F_SETFD,
            flags | nix::libc::FD_CLOEXEC,
        ) == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Close every inherited fd above stdio in the forked child — ported from
/// portable-pty's `close_random_fds` (same `/dev/fd` listing shape, same
/// post-fork placement) so the child and its descendants never hold the
/// PTY master or unrelated parent handles (a socket inherited from the
/// server leaks into every shell otherwise).
fn close_random_fds() {
    // Collect first, close after: `read_dir` holds its own fd open while
    // iterating, and closing that one mid-iteration makes the eventual
    // `closedir` fail with EBADF (std panics on it).
    if let Ok(dir) = std::fs::read_dir("/dev/fd") {
        let open: Vec<nix::libc::c_int> = dir
            .flatten()
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<nix::libc::c_int>().ok())
            })
            .filter(|num| *num > 2)
            .collect();
        for num in open {
            // SAFETY: closing an inherited fd in the forked child.
            unsafe { nix::libc::close(num) };
        }
    }
}

/// Open the PTY pair, spawn the child on the slave side, and hand back the
/// master ends plus the child/killer handles.
pub(crate) fn spawn(config: &PtyConfig) -> anyhow::Result<SpawnedPty> {
    let size = nix::pty::Winsize {
        ws_row: config.rows,
        ws_col: config.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pair = nix::pty::openpty(Some(&size), None).context("failed to open PTY pair")?;
    let master_fd = pair.master;
    let slave_fd = pair.slave;
    set_cloexec(&master_fd).context("failed to cloexec PTY master")?;
    set_cloexec(&slave_fd).context("failed to cloexec PTY slave")?;

    // The slave becomes the child's stdio; the parent keeps its dup only
    // until the spawn returns (dropping it lets the master see EOF once
    // the child exits).
    let slave_stdio = |fd: &OwnedFd| -> anyhow::Result<Stdio> {
        let dup = fd.try_clone().context("failed to dup PTY slave")?;
        Ok(Stdio::from(File::from(dup)))
    };
    let stdin = slave_stdio(&slave_fd)?;
    let stdout = slave_stdio(&slave_fd)?;
    let stderr = slave_stdio(&slave_fd)?;

    // check-spawn-usage whitelist: the child must land on the PTY slave
    // via the pre-exec session setup below, not through the stdio wrappers
    // (`new_command` hands the caller a plain detached process).
    let mut cmd = Command::new(&config.program);
    cmd.args(&config.args)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(stderr);
    if config.cwd.is_dir() {
        cmd.current_dir(&config.cwd);
    } else {
        tracing::debug!(
            "PTY config cwd {:?} is not a directory, inheriting process cwd",
            config.cwd
        );
    }
    for (key, value) in &config.env {
        cmd.env(key, value);
    }

    // SAFETY: the pre-exec closure only calls async-signal-safe libc
    // functions (signal/sigprocmask/setsid/ioctl) between fork and exec —
    // the same setup portable-pty performs, so the child becomes a session
    // leader with the PTY slave as its controlling terminal (`TIOCSCTTY`
    // on fd 0, which the slave dups above occupy).
    #[allow(clippy::cast_lossless)]
    unsafe {
        cmd.pre_exec(|| {
            // Reset inherited signal dispositions (a parent shell may have
            // set e.g. SIGINT to ignore — the child deserves the defaults).
            for signo in [
                nix::libc::SIGCHLD,
                nix::libc::SIGHUP,
                nix::libc::SIGINT,
                nix::libc::SIGQUIT,
                nix::libc::SIGTERM,
                nix::libc::SIGALRM,
            ] {
                nix::libc::signal(signo, nix::libc::SIG_DFL);
            }
            let empty_set: nix::libc::sigset_t = std::mem::zeroed();
            nix::libc::sigprocmask(nix::libc::SIG_SETMASK, &empty_set, std::ptr::null_mut());

            if nix::libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            // Make the pty the controlling terminal — without this,
            // SIGWINCH is not delivered on resize among other effects.
            if nix::libc::ioctl(0, nix::libc::TIOCSCTTY as _, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            close_random_fds();
            Ok(())
        });
    }

    let mut child = cmd.spawn().context("failed to spawn PTY child process")?;
    // The child holds slave dups of its own; ours are the handles to drop.
    child.stdin.take();
    child.stdout.take();
    child.stderr.take();
    drop(slave_fd);

    let child_pid = Some(child.id());
    let killer = Killer(nix::unistd::Pid::from_raw(child.id() as i32));

    // The master feeds both the reader thread and the writer handle.
    // try_clone keeps the fds independent (the reader hits EOF on its own
    // when the slave closes; the writer stays usable until dropped).
    let reader = EioAsEofReader(File::from(
        master_fd
            .try_clone()
            .context("failed to clone PTY master for reading")?,
    ));
    let writer = File::from(
        master_fd
            .try_clone()
            .context("failed to clone PTY master for writing")?,
    );

    Ok(SpawnedPty {
        master: MasterHandle(master_fd),
        reader: Box::new(reader),
        writer: Box::new(writer),
        child: Arc::new(Mutex::new(ChildHandle(child))),
        killer,
        child_pid,
    })
}
