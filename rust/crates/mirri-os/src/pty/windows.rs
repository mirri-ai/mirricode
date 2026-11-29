//! Windows PTY backend — ConPTY (`CreatePseudoConsole`) + `CreateProcessW`
//! with a pseudoconsole attribute list.
//!
//! Ported from `portable-pty` 0.9.0's `src/win/` (conpty.rs, psuedocon.rs,
//! procthreadattr.rs, mod.rs; MIT, © wez) onto `windows-sys` + std handle
//! types — the crate this module replaces. One deliberate difference: the
//! console functions are linked statically, so the terminal panel requires
//! Windows 10 October 2018 or newer (portable-pty probed for the exports at
//! runtime; our desktop baseline is well past that).
//!
//! Runtime verification status: compile-checked via
//! `cargo check --target x86_64-pc-windows-msvc`; the Windows terminal path
//! has no automated runtime coverage (same as the portable-pty era).

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::mem;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex};

use anyhow::{ensure, Context as _};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
    PSEUDOCONSOLE_INHERIT_CURSOR,
};

// Parity with portable-pty's psuedocon.rs flag set (0x7): the two newer
// flags are not yet exported by windows-sys. RESIZE_QUIRK fixes resize
// behaviour for full-screen apps; WIN32_INPUT_MODE switches the console to
// VT input encoding (win32-input-mode sequences), which is what the web
// terminal's keystrokes are delivered as.
const PSEUDOCONSOLE_RESIZE_QUIRK: u32 = 0x2;
const PSEUDOCONSOLE_WIN32_INPUT_MODE: u32 = 0x4;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, GetProcessId,
    InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use super::{PtyConfig, SpawnedPty};

// ---------------------------------------------------------------------------
// ConPTY wrapper (psuedocon.rs)
// ---------------------------------------------------------------------------

/// The pseudoconsole: the `HPCON` plus the size we last commanded (ConPTY
/// has no query API — the application owns the size, exactly like the
/// `get_size` tracking portable-pty's ConPtyMasterPty does).
pub(crate) struct MasterHandle {
    con: HPCON,
    size: Mutex<(u16, u16)>,
}

// SAFETY: `HPCON` is an opaque kernel handle; the Win32 console APIs accept
// it from any thread (portable-pty carries the same impls).
unsafe impl Send for MasterHandle {}
unsafe impl Sync for MasterHandle {}

impl Drop for MasterHandle {
    fn drop(&mut self) {
        unsafe { ClosePseudoConsole(self.con) };
    }
}

impl MasterHandle {
    fn new(cols: u16, rows: u16, input: HANDLE, output: HANDLE) -> anyhow::Result<Self> {
        let mut con: HPCON = 0;
        let result = unsafe {
            CreatePseudoConsole(
                COORD {
                    X: cols as i16,
                    Y: rows as i16,
                },
                input,
                output,
                PSEUDOCONSOLE_INHERIT_CURSOR
                    | PSEUDOCONSOLE_RESIZE_QUIRK
                    | PSEUDOCONSOLE_WIN32_INPUT_MODE,
                &mut con,
            )
        };
        ensure!(
            result == 0,
            "failed to create pseudo console: HRESULT {result}"
        );
        Ok(Self {
            con,
            size: Mutex::new((cols, rows)),
        })
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let result = unsafe {
            ResizePseudoConsole(
                self.con,
                COORD {
                    X: cols as i16,
                    Y: rows as i16,
                },
            )
        };
        if result != 0 {
            return Err(io::Error::other(format!(
                "failed to resize pseudo console: HRESULT {result}"
            )));
        }
        *self.size.lock().unwrap() = (cols, rows);
        Ok(())
    }

    pub(crate) fn get_size(&self) -> io::Result<(u16, u16)> {
        Ok(*self.size.lock().unwrap())
    }
}

// ---------------------------------------------------------------------------
// Child + killer (win/mod.rs)
// ---------------------------------------------------------------------------

/// Thread-safe kill handle — a duplicated process handle (the `Child`'s
/// own handle is owned by the reader thread).
pub(crate) struct Killer(OwnedHandle);

impl Killer {
    pub(crate) fn kill(&self) -> io::Result<()> {
        // 127 is portable-pty's ProcessSignaller exit code — kept so a
        // killed terminal reports the same exit status it always did.
        if unsafe { TerminateProcess(self.0.as_raw_handle() as HANDLE, 127) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// The child handle owned by the reader thread. Windows processes carry no
/// signal state — `GetExitCodeProcess` is the whole story (parity with
/// portable-pty: the raw exit code is the wire code).
pub(crate) struct ChildHandle {
    proc: OwnedHandle,
}

impl ChildHandle {
    pub(crate) fn wait(&mut self) -> Option<i32> {
        unsafe {
            WaitForSingleObject(self.proc.as_raw_handle() as HANDLE, INFINITE);
        }
        let mut status: u32 = 0;
        let res = unsafe { GetExitCodeProcess(self.proc.as_raw_handle() as HANDLE, &mut status) };
        if res != 0 {
            Some(status as i32)
        } else {
            tracing::warn!("PTY child wait error: {}", io::Error::last_os_error());
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Spawn (conpty.rs + psuedocon.rs `spawn_command`)
// ---------------------------------------------------------------------------

/// `Pipe::new()` equivalent — a pair of inherited-handle-safe pipe ends.
struct PipePair {
    read: OwnedHandle,
    write: OwnedHandle,
}

fn create_pipe() -> anyhow::Result<PipePair> {
    let mut read: HANDLE = ptr::null_mut();
    let mut write: HANDLE = ptr::null_mut();
    let ok = unsafe { CreatePipe(&mut read, &mut write, ptr::null(), 0) };
    ensure!(ok != 0, "CreatePipe failed: {}", io::Error::last_os_error());
    Ok(PipePair {
        // SAFETY: the handles are fresh, owned, and non-null on success.
        read: unsafe { OwnedHandle::from_raw_handle(read as RawHandle) },
        write: unsafe { OwnedHandle::from_raw_handle(write as RawHandle) },
    })
}

pub(crate) fn spawn(config: &PtyConfig) -> anyhow::Result<SpawnedPty> {
    // ConPTY's input is a pipe WE write to; its output is a pipe WE read.
    let con_in = create_pipe().context("failed to create PTY input pipe")?;
    let con_out = create_pipe().context("failed to create PTY output pipe")?;

    let master = MasterHandle::new(
        config.cols,
        config.rows,
        con_in.read.as_raw_handle() as HANDLE,
        con_out.write.as_raw_handle() as HANDLE,
    )
    .context("failed to open pseudo console")?;
    // The console dup'd the ends passed to `CreatePseudoConsole`; ours are
    // no longer needed (dropping closes them — portable-pty does the same).
    drop(con_in.read);
    drop(con_out.write);

    // --- command line (cmdbuilder's win `cmdline` + `append_quoted`) -------
    let exe: OsString = search_path(Path::new(&config.program));
    let mut cmdline: Vec<u16> = Vec::new();
    append_quoted(&exe, &mut cmdline);
    for arg in &config.args {
        cmdline.push(' ' as u16);
        anyhow::ensure!(
            !arg.encode_utf16().any(|c| c == 0),
            "invalid encoding for command line argument {arg:?}"
        );
        append_quoted(std::ffi::OsStr::new(arg), &mut cmdline);
    }
    cmdline.push(0);
    let mut exe_wide: Vec<u16> = exe.encode_wide().collect();
    exe_wide.push(0);

    // --- environment block (base env + config overrides, wide) -----------
    let mut env_block: Vec<u16> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (key, value) in &config.env {
        let key_upper = key.to_uppercase();
        env_block.extend(key.encode_utf16());
        env_block.push(b'=' as u16);
        env_block.extend(value.encode_utf16());
        env_block.push(0);
        seen.push(key_upper);
    }
    for (key, value) in std::env::vars() {
        if seen.iter().any(|k| *k == key.to_uppercase()) {
            continue;
        }
        env_block.extend(key.encode_utf16());
        env_block.push(b'=' as u16);
        env_block.extend(value.encode_utf16());
        env_block.push(0);
    }
    env_block.push(0);

    // --- current directory (cwd when it is a real directory) -------------
    let cwd_wide: Option<Vec<u16>> = config.cwd.is_dir().then(|| {
        let mut wide: Vec<u16> = if config.cwd.is_relative() {
            match std::env::current_dir() {
                Ok(ccwd) => ccwd.join(&config.cwd).as_os_str().encode_wide().collect(),
                Err(_) => config.cwd.as_os_str().encode_wide().collect(),
            }
        } else {
            config.cwd.as_os_str().encode_wide().collect()
        };
        wide.push(0);
        wide
    });

    // --- STARTUPINFOEXW with the pseudoconsole attribute -----------------
    let mut si: STARTUPINFOEXW = unsafe { mem::zeroed() };
    si.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
    // Keep the child's stdio off the parent's redirected handles — the
    // pseudoconsole owns its stdio.
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
    si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
    si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;

    let mut attrs = ProcThreadAttributeList::with_capacity(1)?;
    attrs.set_pty(master.con)?;
    si.lpAttributeList = attrs.as_mut_ptr();

    let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
    let ok = unsafe {
        CreateProcessW(
            exe_wide.as_ptr(),
            cmdline.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr() as *const _,
            cwd_wide.as_ref().map(|c| c.as_ptr()).unwrap_or(ptr::null()),
            &si.StartupInfo,
            &mut pi,
        )
    };
    if ok == 0 {
        let error = io::Error::last_os_error();
        anyhow::bail!(
            "CreateProcessW `{:?}` in cwd `{:?}` failed: {error}",
            config.program,
            config.cwd
        );
    }

    // SAFETY: both handles are fresh and owned by us; the thread handle is
    // dropped immediately (we never join it), the process handle is kept.
    let proc = unsafe { OwnedHandle::from_raw_handle(pi.hProcess as RawHandle) };
    drop(unsafe { OwnedHandle::from_raw_handle(pi.hThread as RawHandle) });
    let child_pid = Some(unsafe { GetProcessId(proc.as_raw_handle() as HANDLE) });

    let reader = File::from(
        con_out
            .read
            .try_clone()
            .context("failed to clone PTY reader")?,
    );
    let writer = File::from(con_in.write);

    Ok(SpawnedPty {
        master,
        reader: Box::new(reader),
        writer: Box::new(writer),
        child: Arc::new(Mutex::new(ChildHandle {
            proc: proc.try_clone().context("failed to clone child handle")?,
        })),
        killer: Killer(proc),
        child_pid,
    })
}

// ---------------------------------------------------------------------------
// ProcThreadAttributeList (procthreadattr.rs)
// ---------------------------------------------------------------------------

struct ProcThreadAttributeList {
    data: Vec<u8>,
}

impl ProcThreadAttributeList {
    fn with_capacity(num_attributes: u32) -> anyhow::Result<Self> {
        let mut bytes_required: usize = 0;
        unsafe {
            InitializeProcThreadAttributeList(
                ptr::null_mut(),
                num_attributes,
                0,
                &mut bytes_required,
            )
        };
        // Zero-initialised rather than `with_capacity` + `set_len`: the
        // Win32 attribute-list API overwrites the bytes anyway.
        let mut data = vec![0u8; bytes_required];

        let attr_ptr = data.as_mut_ptr() as *mut _;
        let res = unsafe {
            InitializeProcThreadAttributeList(attr_ptr, num_attributes, 0, &mut bytes_required)
        };
        ensure!(
            res != 0,
            "InitializeProcThreadAttributeList failed: {}",
            io::Error::last_os_error()
        );
        Ok(Self { data })
    }

    fn as_mut_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.data.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
    }

    fn set_pty(&mut self, con: HPCON) -> anyhow::Result<()> {
        let res = unsafe {
            UpdateProcThreadAttribute(
                self.as_mut_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                con as *const _,
                mem::size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        ensure!(
            res != 0,
            "UpdateProcThreadAttribute failed: {}",
            io::Error::last_os_error()
        );
        Ok(())
    }
}

impl Drop for ProcThreadAttributeList {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.as_mut_ptr()) };
    }
}

// ---------------------------------------------------------------------------
// Command-line quoting (cmdbuilder.rs `append_quoted`, itself borrowed from
// rust-subprocess' `ArgvQuote` — http://tinyurl.com/zmgtnls)
// ---------------------------------------------------------------------------

fn append_quoted(arg: &std::ffi::OsStr, cmdline: &mut Vec<u16>) {
    if !arg.is_empty()
        && !arg.encode_wide().any(|c| {
            c == ' ' as u16
                || c == '\t' as u16
                || c == '\n' as u16
                || c == '\x0b' as u16
                || c == '\"' as u16
        })
    {
        cmdline.extend(arg.encode_wide());
        return;
    }
    cmdline.push('"' as u16);

    let arg: Vec<u16> = arg.encode_wide().collect();
    let mut i = 0;
    while i < arg.len() {
        let mut num_backslashes = 0;
        while i < arg.len() && arg[i] == '\\' as u16 {
            i += 1;
            num_backslashes += 1;
        }

        if i == arg.len() {
            // Escape all backslashes, but let the terminating double
            // quotation mark we add below be interpreted as a
            // metacharacter.
            for _ in 0..(num_backslashes * 2) {
                cmdline.push('\\' as u16);
            }
            break;
        } else if arg[i] == '"' as u16 {
            // Escape all backslashes and the following double quotation
            // mark.
            for _ in 0..(num_backslashes * 2 + 1) {
                cmdline.push('\\' as u16);
            }
            cmdline.push(arg[i]);
        } else {
            // Backslashes aren't special here.
            for _ in 0..num_backslashes {
                cmdline.push('\\' as u16);
            }
            cmdline.push(arg[i]);
        }

        i += 1;
    }

    // Terminate the argument with a double quote.
    cmdline.push('"' as u16);
}

/// `PATH` + `PATHEXT` lookup (cmdbuilder's win `search_path`).
fn search_path(exe: &Path) -> OsString {
    let path = std::env::var_os("PATH");
    if let Some(path) = path {
        let extensions = std::env::var_os("PATHEXT").unwrap_or_else(|| OsString::from(".EXE"));
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join(exe);
            if candidate.exists() {
                return candidate.into_os_string();
            }
            for ext in std::env::split_paths(&extensions) {
                let ext = ext.to_str().expect("PATHEXT entries must be utf8");
                let path = dir.join(exe).with_extension(&ext[1..]);
                if path.exists() {
                    return path.into_os_string();
                }
            }
        }
    }
    exe.as_os_str().to_owned()
}
