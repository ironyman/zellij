use crate::console_host_windows::PseudoConsole;
use crate::os_input_output::{resolve_command, AsyncReader, PaneEnv};
use crate::panes::PaneId;

use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    io, mem,
    os::windows::ffi::OsStrExt,
    os::windows::io::{FromRawHandle, IntoRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use tokio::net::windows::named_pipe::NamedPipeServer;

use windows_sys::core::HRESULT;
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, FreeLibrary, DUPLICATE_SAME_ACCESS, ERROR_IO_PENDING, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, GenerateConsoleCtrlEvent, ResizePseudoConsole, COORD,
    CTRL_C_EVENT, HPCON,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
};
use windows_sys::Win32::System::Pipes::{
    CreateNamedPipeW, CreatePipe, PeekNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
    GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcess, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

use zellij_utils::{errors::prelude::*, input::command::RunCommand};

use crate::handoff::TerminalHandles;

pub use async_trait::async_trait;

// Not exported by windows-sys; value from the Windows SDK.
const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x00020016;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x00080000;
const PIPE_ACCESS_INBOUND: u32 = 0x00000001;
const PIPE_TYPE_BYTE: u32 = 0;
const PIPE_WAIT: u32 = 0;
const GENERIC_WRITE: u32 = 0x40000000;

/// Monotonic counter so each ConPTY output pipe gets a unique name, even when
/// re-spawning on the same `terminal_id` (the old async reader may still hold
/// the previous pipe handle).
static PIPE_SEQ: AtomicU64 = AtomicU64::new(0);

// --- ConPTY API loader ---------------------------------------------------
//
// The pseudoconsole implementation baked into `kernel32.dll` predates a
// lot of the terminal-emulation work Microsoft has done in the console
// host code that lives in `microsoft/terminal`. That newer implementation
// forwards VT queries from the child to the consumer (so apps inside a
// pane can, for example, ask the host for its fg/bg via OSC 10/11 and
// actually get an answer), supports more VT sequences, and carries years
// of accumulated bug fixes.
//
// The kernel32 one also drops every DCS, APC and PM sequence a child
// writes, which breaks nested Zellij session detection (the guest
// announces itself with a DCS) as well as sixel and kitty graphics.
//
// Microsoft publishes the newer pseudoconsole (`conpty.dll` +
// `OpenConsole.exe`) as the `Microsoft.Windows.Console.ConPTY` NuGet
// package, and some apps bundle it (WezTerm, Visual Studio's terminal
// component). `conpty.dll` starts the `OpenConsole.exe` that sits next to
// it; without one it quietly falls back to the system console host, so we
// only use a `conpty.dll` that has its `OpenConsole.exe` beside it.
//
// Where we look, in order:
// - `ZELLIJ_CONPTY_DLL`, if set: a path to a `conpty.dll`, or `system` to
//   always use kernel32.
// - zellij's own folder, then each absolute folder on PATH. Unlike
//   loading by bare name, this never looks in the current directory, so a
//   `conpty.dll` in whatever folder zellij was started from is not loaded.
// - Otherwise, kernel32.
//
// Which backend was picked, and from where, is logged once at startup.

const CONPTY_DLL_ENV_VAR: &str = "ZELLIJ_CONPTY_DLL";
const CONPTY_DLL_NAME: &str = "conpty.dll";
const OPEN_CONSOLE_EXE_NAME: &str = "OpenConsole.exe";

/// Where to get the pseudoconsole from.
#[derive(Debug, PartialEq)]
enum ConptySource {
    /// kernel32's pseudoconsole.
    System,
    /// Exactly this `conpty.dll`, from `ZELLIJ_CONPTY_DLL`.
    Explicit(PathBuf),
    /// The first usable `conpty.dll` in these folders, in order.
    Search(Vec<PathBuf>),
}

fn conpty_source(
    override_value: Option<OsString>,
    exe_dir: Option<PathBuf>,
    path_var: Option<OsString>,
) -> ConptySource {
    if let Some(value) = override_value.filter(|value| !value.is_empty()) {
        if value.to_string_lossy().eq_ignore_ascii_case("system") {
            return ConptySource::System;
        }
        return ConptySource::Explicit(PathBuf::from(value));
    }
    let mut dirs: Vec<PathBuf> = exe_dir.into_iter().collect();
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(&path_var) {
            if dir.is_absolute() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    ConptySource::Search(dirs)
}

/// Why a `conpty.dll` can't be used, checked before loading it.
fn conpty_dll_problem(dll: &Path) -> Option<String> {
    if !dll.is_file() {
        return Some("the file does not exist".to_owned());
    }
    if !dll.with_file_name(OPEN_CONSOLE_EXE_NAME).is_file() {
        return Some(format!(
            "{} is not in the same folder (without it, conpty.dll falls back to the system \
             console host)",
            OPEN_CONSOLE_EXE_NAME
        ));
    }
    None
}

pub(crate) type CreatePseudoConsoleFn =
    unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
pub(crate) type ResizePseudoConsoleFn = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
pub(crate) type ClosePseudoConsoleFn = unsafe extern "system" fn(HPCON);

pub(crate) struct ConptyApi {
    pub(crate) create: CreatePseudoConsoleFn,
    pub(crate) resize: ResizePseudoConsoleFn,
    pub(crate) close: ClosePseudoConsoleFn,
    /// A `conpty.dll` was found and loaded (instead of kernel32's pseudoconsole).
    pub(crate) from_dll: bool,
    /// ...in a folder on PATH, where it belongs to another app (eg. WezTerm) and may be old: an
    /// old OpenConsole drops the replies to queries it doesn't know, such as the OSC 7501 one
    /// AI agents wait for before they report their status. `auto` uses it only when the
    /// installed Windows Terminal's OpenConsole can't be started.
    pub(crate) from_path: bool,
}

// The function pointers are plain fn pointers and thread-safe.
unsafe impl Sync for ConptyApi {}
unsafe impl Send for ConptyApi {}

impl ConptyApi {
    fn load() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let source = conpty_source(
            std::env::var_os(CONPTY_DLL_ENV_VAR),
            exe_dir.clone(),
            std::env::var_os("PATH"),
        );
        match source {
            ConptySource::System => {
                log::info!(
                    "Windows pseudoconsole: {}=system, using the system default from \
                     kernel32.dll.",
                    CONPTY_DLL_ENV_VAR
                );
            },
            ConptySource::Explicit(dll) => match Self::try_load_conpty_dll(&dll) {
                Ok(api) => return api,
                Err(problem) => log::warn!(
                    "Windows pseudoconsole: {} is set to {}, but {}. Using the system default \
                     from kernel32.dll.",
                    CONPTY_DLL_ENV_VAR,
                    dll.display(),
                    problem
                ),
            },
            ConptySource::Search(dirs) => {
                for dir in &dirs {
                    let dll = dir.join(CONPTY_DLL_NAME);
                    if !dll.is_file() {
                        continue;
                    }
                    match Self::try_load_conpty_dll(&dll) {
                        Ok(api) => {
                            return Self {
                                from_path: exe_dir.as_ref() != Some(dir),
                                ..api
                            }
                        },
                        Err(problem) => log::warn!(
                            "Windows pseudoconsole: skipping {}: {}.",
                            dll.display(),
                            problem
                        ),
                    }
                }
                log::info!(
                    "Windows pseudoconsole: using the system default from kernel32.dll. It drops \
                     some escape sequences programs rely on, which breaks nested Zellij \
                     sessions, sixel and kitty graphics, and OSC 10/11 color queries. To use \
                     the newer one, get conpty.dll and OpenConsole.exe (from Microsoft's \
                     Microsoft.Windows.Console.ConPTY NuGet package, or from an app that \
                     bundles them such as WezTerm) and put both next to zellij.exe or in a \
                     folder on PATH, or set {} to the path of conpty.dll.",
                    CONPTY_DLL_ENV_VAR
                );
            },
        }
        Self {
            create: CreatePseudoConsole,
            resize: ResizePseudoConsole,
            close: ClosePseudoConsole,
            from_dll: false,
            from_path: false,
        }
    }

    fn try_load_conpty_dll(dll: &Path) -> std::result::Result<Self, String> {
        if let Some(problem) = conpty_dll_problem(dll) {
            return Err(problem);
        }
        let wide_path: Vec<u16> = dll.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            // Resolve conpty.dll's own dependencies from its folder and the
            // system folders only, never from the current directory.
            let hmod = LoadLibraryExW(
                wide_path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            );
            if hmod.is_null() {
                return Err(format!(
                    "it could not be loaded ({})",
                    io::Error::last_os_error()
                ));
            }
            let functions = (
                GetProcAddress(hmod, b"CreatePseudoConsole\0".as_ptr()),
                GetProcAddress(hmod, b"ResizePseudoConsole\0".as_ptr()),
                GetProcAddress(hmod, b"ClosePseudoConsole\0".as_ptr()),
            );
            let (Some(create), Some(resize), Some(close)) = functions else {
                FreeLibrary(hmod);
                return Err("it does not export the pseudoconsole functions".to_owned());
            };
            let path = module_path(hmod).unwrap_or_else(|| dll.display().to_string());
            log::info!(
                "Windows pseudoconsole: loaded conpty.dll from {}. Child processes use it \
                 instead of the system default in kernel32.dll.",
                path
            );
            Ok(Self {
                create: mem::transmute::<_, CreatePseudoConsoleFn>(create),
                resize: mem::transmute::<_, ResizePseudoConsoleFn>(resize),
                close: mem::transmute::<_, ClosePseudoConsoleFn>(close),
                from_dll: true,
                from_path: false,
            })
        }
    }
}

/// Resolve the full on-disk path of a loaded module for logging.
/// Returns None on API failure.
unsafe fn module_path(hmod: *mut core::ffi::c_void) -> Option<String> {
    let mut buf = vec![0u16; 260]; // start at MAX_PATH; grow if needed
    loop {
        let len = GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32);
        if len == 0 {
            return None;
        }
        // If len == buf.len(), Win32 truncated and did not null-terminate.
        // Grow and retry (with a sanity cap to avoid runaway allocation).
        if (len as usize) < buf.len() {
            buf.truncate(len as usize);
            return Some(String::from_utf16_lossy(&buf));
        }
        if buf.len() >= 32_768 {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

pub(crate) fn conpty_api() -> &'static ConptyApi {
    static API: OnceLock<ConptyApi> = OnceLock::new();
    API.get_or_init(ConptyApi::load)
}

/// Per-terminal ConPTY state.
struct ConPtyTerminal {
    pty: Option<PseudoConsole>,
    input_write_handle: HANDLE,
    /// For a handoff: the program's process, its pid, and the end of the output pipe that the
    /// async reader reads
    child: HANDLE,
    child_pid: u32,
    output_read_handle: HANDLE,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// A handle to what `handle` is, in the process `target` (ours by default).
fn duplicate(handle: HANDLE, target: Option<HANDLE>) -> io::Result<HANDLE> {
    let mut duplicated: HANDLE = std::ptr::null_mut();
    let ours = unsafe { GetCurrentProcess() };
    let ok = unsafe {
        DuplicateHandle(
            ours,
            handle,
            target.unwrap_or(ours),
            &mut duplicated,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(duplicated)
}

// HANDLE/HPCON are raw pointers in windows-sys >= 0.59; OS handles are
// safe to send across threads.
unsafe impl Send for ConPtyTerminal {}
unsafe impl Sync for ConPtyTerminal {}

impl Drop for ConPtyTerminal {
    fn drop(&mut self) {
        unsafe {
            // Close the pseudo console first — it may write a final VT frame
            // to the output pipe. The async reader task (if still alive) will
            // drain it. Then close the remaining handle.
            drop(self.pty.take());
            CloseHandle(self.input_write_handle);
            CloseHandle(self.child);
            CloseHandle(self.output_read_handle);
        }
    }
}

/// Reads the output of a terminal taken over from another server (see `handoff`), on a thread of
/// its own: its pipe stays bound to the completion port of the server that made it, so Tokio
/// cannot read it.
struct TakenOverReader {
    chunks: tokio::sync::mpsc::Receiver<Vec<u8>>,
}

impl TakenOverReader {
    fn new(output: OwnedHandle, terminal_id: u32) -> io::Result<Self> {
        let (sender, chunks) = tokio::sync::mpsc::channel(4);
        std::thread::Builder::new()
            .name(format!("terminal_{}", terminal_id))
            .spawn(move || {
                let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
                if event.is_null() {
                    log::error!("Could not read terminal {}", terminal_id);
                    return;
                }
                let event = unsafe { OwnedHandle::from_raw_handle(event) };
                let mut buffer = vec![0u8; 65536];
                loop {
                    match read_apart(&output, &event, &mut buffer) {
                        Ok(0) => continue,
                        Ok(read) => {
                            if sender.blocking_send(buffer[..read].to_vec()).is_err() {
                                break;
                            }
                        },
                        // (the console host is gone)
                        Err(_) => break,
                    }
                }
            })?;
        Ok(TakenOverReader { chunks })
    }
}

/// Reads from an overlapped `file` and waits for it, without telling the completion port the file
/// is bound to: that is what the lowest bit of the event asks for (see `GetQueuedCompletionStatus`).
fn read_apart(file: &OwnedHandle, event: &OwnedHandle, buffer: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    let file = file.as_raw_handle() as HANDLE;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = (event.as_raw_handle() as usize | 1) as HANDLE;
    let mut read = 0;
    unsafe {
        let ok = ReadFile(
            file,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            std::ptr::null_mut(),
            &mut overlapped,
        );
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        if GetOverlappedResult(file, &overlapped, &mut read, 1) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(read as usize)
}

#[async_trait]
impl AsyncReader for TakenOverReader {
    async fn read_chunk(&mut self, _max: usize) -> Result<Vec<u8>, io::Error> {
        // (nothing: the end)
        Ok(self.chunks.recv().await.unwrap_or_default())
    }
}

/// An `AsyncReader` backed by a named pipe connected to ConPTY output.
///
/// Construction stores the raw `OwnedHandle`. The first `read()` call promotes
/// it to a `NamedPipeServer` (IOCP registration requires a live Tokio reactor,
/// which is not available at `spawn_terminal` time).
struct ConPtyAsyncReader {
    pending: Option<OwnedHandle>,
    pipe: Option<NamedPipeServer>,
}

// OwnedHandle is Send+Sync; NamedPipeServer is Send.
// The reader is only ever used from a single async task (via &mut self),
// so Sync is safe.
unsafe impl Sync for ConPtyAsyncReader {}

impl ConPtyAsyncReader {
    fn new(handle: OwnedHandle) -> Self {
        Self {
            pending: Some(handle),
            pipe: None,
        }
    }
}

#[async_trait]
impl AsyncReader for ConPtyAsyncReader {
    async fn read_chunk(&mut self, max: usize) -> Result<Vec<u8>, io::Error> {
        let pipe = self.pipe()?;
        loop {
            pipe.readable().await?;
            let mut buf = vec![0u8; max];
            match pipe.try_read(&mut buf) {
                Ok(n) => return Ok(buf[..n].to_vec()),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl ConPtyAsyncReader {
    fn pipe(&mut self) -> Result<&mut NamedPipeServer, io::Error> {
        if let Some(handle) = self.pending.take() {
            let pipe = unsafe { NamedPipeServer::from_raw_handle(handle.into_raw_handle()) }?;
            self.pipe = Some(pipe);
        }
        Ok(self
            .pipe
            .as_mut()
            .expect("ConPtyAsyncReader used after init"))
    }
}

// ---------------------------------------------------------------------------
// Helper utilities
// ---------------------------------------------------------------------------

/// Encode a Rust string as null-terminated UTF-16.
fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Quote a single argument per the `CommandLineToArgvW` convention.
///
/// Rules:
///   * n backslashes not followed by a quote are n literal backslashes.
///   * 2n backslashes followed by a quote produce n backslashes and a
///     delimiting quote.
///   * 2n+1 backslashes followed by a quote produce n backslashes and
///     a literal quote.
fn append_quoted_arg(cmdline: &mut String, arg: &str) {
    if !(arg.is_empty() || arg.contains(' ') || arg.contains('\t') || arg.contains('"')) {
        cmdline.push_str(arg);
        return;
    }
    cmdline.push('"');
    let mut backslashes: usize = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                cmdline.push('\\');
            }
            backslashes = 0;
            cmdline.push('"');
        } else {
            for _ in 0..backslashes {
                cmdline.push('\\');
            }
            backslashes = 0;
            cmdline.push(ch);
        }
    }
    // Double any trailing backslashes so the closing quote still terminates
    // the argument rather than being escaped.
    for _ in 0..(backslashes * 2) {
        cmdline.push('\\');
    }
    cmdline.push('"');
}

/// Build a Windows command-line string from a `RunCommand`, following the
/// `CommandLineToArgvW` quoting convention.
fn build_command_line_string(cmd: &RunCommand) -> String {
    let mut cmdline = String::new();

    // Executable — always quote to handle spaces in paths.
    let exe = cmd.command.to_string_lossy();
    cmdline.push('"');
    cmdline.push_str(&exe);
    cmdline.push('"');

    for arg in &cmd.args {
        cmdline.push(' ');
        append_quoted_arg(&mut cmdline, arg);
    }
    // already quoted, as written in the config
    if let Some(appended) = crate::shell_integration::appended_args(cmd) {
        cmdline.push(' ');
        cmdline.push_str(&appended);
    }

    cmdline
}

fn build_command_line(cmd: &RunCommand) -> Vec<u16> {
    to_wide(&build_command_line_string(cmd))
}

/// Build a UTF-16 environment block (each entry `KEY=VALUE\0`, terminated by
/// an extra `\0`) from the current process environment, adding
/// `ZELLIJ_PANE_ID`.
fn build_environment_block(terminal_id: u32, pane_env: &PaneEnv) -> Vec<u16> {
    let mut variables: BTreeMap<String, String> = std::env::vars()
        .filter(|(key, _)| !key.eq_ignore_ascii_case("ZELLIJ_PANE_ID"))
        .collect();
    for (key, value) in pane_env {
        variables.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
        if let Some(value) = value {
            variables.insert(key.clone(), value.clone());
        }
    }
    let mut block: Vec<u16> = Vec::new();
    for (key, value) in variables {
        let entry = format!("{}={}", key, value);
        block.extend(OsStr::new(&entry).encode_wide());
        block.push(0);
    }
    let pane_entry = format!("ZELLIJ_PANE_ID={}", terminal_id);
    block.extend(OsStr::new(&pane_entry).encode_wide());
    block.push(0);
    block.push(0); // double-null terminator
    block
}

/// Create an overlapped named-pipe pair for ConPTY output.
///
/// Returns `(server_read_handle, client_write_handle)` where the server
/// (read) end has `FILE_FLAG_OVERLAPPED` for IOCP and the client (write) end
/// is synchronous (required by ConPTY).
fn create_overlapped_output_pipe(terminal_id: u32) -> io::Result<(HANDLE, HANDLE)> {
    let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(
        r"\\.\pipe\zellij-pty-{}-{}-{}",
        std::process::id(),
        terminal_id,
        seq
    );
    let wide_name = to_wide(&name);
    let private = zellij_utils::pipe_access::PrivateAttributes::new()?;
    let attributes = private.attributes();

    let server = unsafe {
        CreateNamedPipeW(
            wide_name.as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,     // max instances
            0,     // out buffer (we only read)
            65536, // in buffer
            0,     // default timeout
            &attributes,
        )
    };
    if server == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    let client = unsafe {
        CreateFileW(
            wide_name.as_ptr(),
            GENERIC_WRITE,
            0,                    // no sharing
            std::ptr::null(),     // default security
            OPEN_EXISTING,        // pipe already exists
            0,                    // synchronous
            std::ptr::null_mut(), // no template
        )
    };
    if client == INVALID_HANDLE_VALUE {
        unsafe { CloseHandle(server) };
        return Err(io::Error::last_os_error());
    }

    Ok((server, client))
}

/// Spawn a child process attached to the given ConPTY.
///
/// Returns `(process_handle, thread_handle, child_pid)`.
fn spawn_child_process(
    hpcon: HPCON,
    cmd: &RunCommand,
    terminal_id: u32,
    pane_env: &PaneEnv,
) -> io::Result<(HANDLE, HANDLE, u32)> {
    // --- proc thread attribute list ---
    let mut attr_size: usize = 0;
    unsafe {
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size);
    }
    let mut attr_buf = vec![0u8; attr_size];
    let attr_list = attr_buf.as_mut_ptr().cast();

    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
        return Err(io::Error::last_os_error());
    }

    // N.B. For PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, lpValue is the HPCON
    // value itself (not a pointer to it). In C, HPCON is `void*` so passing
    // it directly as PVOID is natural. In Rust, HPCON is `isize`, so we cast
    // the value to a pointer. This matches the Microsoft ConPTY sample.
    // See: https://github.com/microsoft/terminal/issues/6705
    if unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
            hpcon as *const core::ffi::c_void,
            std::mem::size_of::<HPCON>(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        return Err(io::Error::last_os_error());
    }

    // --- startup info ---
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    // Null standard handles make the child use the pseudo console. Without this flag a child
    // takes the server's own standard handles whenever those are redirected (as they are when
    // the server is started without a console), and a shell reading a NUL stdin exits at once.
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.lpAttributeList = attr_list;

    // --- command line & environment ---
    let mut cmd_line = build_command_line(cmd);
    let env_block = build_environment_block(terminal_id, pane_env);

    let cwd: Option<Vec<u16>> = cmd.cwd.as_ref().and_then(|p| {
        if p.exists() && p.is_dir() {
            Some(to_wide(&p.to_string_lossy()))
        } else {
            log::error!(
                "CWD for new pane '{}' does not exist or is not a directory",
                p.display()
            );
            None
        }
    });
    let cwd_ptr = cwd.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());

    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),      // lpApplicationName
            cmd_line.as_mut_ptr(), // lpCommandLine (mutable)
            std::ptr::null(),      // lpProcessAttributes
            std::ptr::null(),      // lpThreadAttributes
            0,                     // bInheritHandles = FALSE
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr().cast(),              // lpEnvironment
            cwd_ptr,                                // lpCurrentDirectory
            &si.StartupInfo as *const STARTUPINFOW, // lpStartupInfo
            &mut pi,                                // lpProcessInformation
        )
    };

    unsafe { DeleteProcThreadAttributeList(attr_list) };

    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok((pi.hProcess, pi.hThread, pi.dwProcessId))
}

fn unread_bytes(pipe: HANDLE) -> u32 {
    let mut unread = 0;
    let ok = unsafe {
        PeekNamedPipe(
            pipe,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut unread,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        0
    } else {
        unread
    }
}

fn terminate_process(pid: u32) -> std::result::Result<(), std::io::Error> {
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let ok = TerminateProcess(handle, 1);
        let error = std::io::Error::last_os_error();
        // (one that ended, whose handle someone still has, cannot be terminated)
        let ended = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        CloseHandle(handle);
        if ok == 0 && !ended {
            return Err(error);
        }
    }
    Ok(())
}

/// Calls `quit_cb` when the program ends (zero CPU: the thread spends all time in kernel wait).
/// Closes `process_handle`.
fn monitor_exit(
    process_handle: HANDLE,
    terminal_id: u32,
    cmd: RunCommand,
    quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
) {
    // Pass the HANDLE through as `usize` because raw pointers are not
    // Send. Windows OS handles are safe to use cross-thread.
    let process_handle_addr = process_handle as usize;
    std::thread::spawn(move || {
        let process_handle = process_handle_addr as HANDLE;
        let exit_code = unsafe {
            WaitForSingleObject(process_handle, INFINITE);
            let mut code: u32 = 0;
            GetExitCodeProcess(process_handle, &mut code);
            CloseHandle(process_handle);
            code
        };
        quit_cb(PaneId::Terminal(terminal_id), Some(exit_code as i32), cmd);
    });
}

// ---------------------------------------------------------------------------
// WindowsPtyBackend
// ---------------------------------------------------------------------------

/// Windows PTY backend using native ConPTY with IOCP-based async I/O.
#[derive(Clone)]
pub(crate) struct WindowsPtyBackend {
    terminals: Arc<Mutex<BTreeMap<u32, Option<ConPtyTerminal>>>>,
    next_terminal_id_counter: Arc<AtomicU32>,
}

impl WindowsPtyBackend {
    pub fn new() -> Result<Self, io::Error> {
        Ok(Self {
            terminals: Arc::new(Mutex::new(BTreeMap::new())),
            next_terminal_id_counter: Arc::new(AtomicU32::new(0)),
        })
    }

    /// Core spawn logic — creates ConPTY, spawns child, sets up exit monitor.
    fn do_spawn(
        &self,
        cmd: RunCommand,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        terminal_id: u32,
        pane_env: &PaneEnv,
    ) -> Result<(Box<dyn AsyncReader>, u32)> {
        let err_context = |c: &RunCommand| {
            format!(
                "failed to spawn terminal for '{}'",
                c.command.to_string_lossy()
            )
        };

        // 1. Output pipe pair (named, overlapped read end for IOCP)
        let (output_read, output_write) =
            create_overlapped_output_pipe(terminal_id).with_context(|| err_context(&cmd))?;

        // 2. Input pipe pair (anonymous, both synchronous)
        let mut input_read: HANDLE = std::ptr::null_mut();
        let mut input_write: HANDLE = std::ptr::null_mut();
        if unsafe { CreatePipe(&mut input_read, &mut input_write, std::ptr::null(), 0) } == 0 {
            unsafe {
                CloseHandle(output_read);
                CloseHandle(output_write);
            }
            return Err(io::Error::last_os_error()).with_context(|| err_context(&cmd));
        }

        // 3. Create pseudo console and 5. spawn the child process in it. If that fails with a
        // console host other than the system one (see `windows_console_host`), retry with the
        // system one.
        let close_pipes = || unsafe {
            CloseHandle(output_read);
            CloseHandle(input_write);
        };
        let spawned = PseudoConsole::create(80, 24, input_read, output_write).and_then(|pty| {
            zellij_utils::startup_profile::mark(format!(
                "pane {}: pseudo console created",
                terminal_id
            ));
            match spawn_child_process(pty.hpcon(), &cmd, terminal_id, pane_env) {
                Ok(spawned) => Ok((pty, spawned)),
                Err(e) if !pty.is_system() => {
                    log::warn!(
                        "Failed to spawn a pane in the console host: {}, using conhost",
                        e
                    );
                    drop(pty);
                    let pty = PseudoConsole::create_system(80, 24, input_read, output_write)?;
                    let spawned = spawn_child_process(pty.hpcon(), &cmd, terminal_id, pane_env)?;
                    Ok((pty, spawned))
                },
                Err(e) => Err(e),
            }
        });

        // 4. The console host duplicated the pipe ends it needs; close our copies.
        unsafe {
            CloseHandle(input_read);
            CloseHandle(output_write);
        }

        let (pty, (process_handle, thread_handle, child_pid)) = match spawned {
            Ok(r) => r,
            Err(e) => {
                close_pipes();
                return Err(e).with_context(|| err_context(&cmd));
            },
        };

        // Thread handle is not needed after spawn.
        unsafe { CloseHandle(thread_handle) };

        // 6. Store per-terminal state
        let child = duplicate(process_handle, None).with_context(|| err_context(&cmd))?;
        let output_read_handle = duplicate(output_read, None).with_context(|| err_context(&cmd))?;
        self.terminals.lock().unwrap().insert(
            terminal_id,
            Some(ConPtyTerminal {
                pty: Some(pty),
                input_write_handle: input_write,
                child,
                child_pid,
                output_read_handle,
            }),
        );

        // 7. Exit-monitoring thread
        monitor_exit(process_handle, terminal_id, cmd, quit_cb);

        // 8. Wrap the output read handle in an async reader
        let owned = unsafe { OwnedHandle::from_raw_handle(output_read as *mut core::ffi::c_void) };
        let reader = Box::new(ConPtyAsyncReader::new(owned)) as Box<dyn AsyncReader>;

        Ok((reader, child_pid))
    }

    pub fn spawn_terminal(
        &self,
        mut cmd: RunCommand,
        failover_cmd: Option<RunCommand>,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
        terminal_id: u32,
        pane_env: &PaneEnv,
    ) -> Result<(Box<dyn AsyncReader>, u32)> {
        zellij_utils::startup_profile::mark(format!(
            "pane {}: spawning {}",
            terminal_id,
            cmd.command.display()
        ));
        if let Some(resolved) = resolve_command(&cmd, pane_env) {
            zellij_utils::startup_profile::mark(format!("pane {}: command resolved", terminal_id));
            cmd.command = resolved;
            let spawned = self.do_spawn(cmd, quit_cb, terminal_id, pane_env);
            zellij_utils::startup_profile::mark(format!("pane {}: spawned", terminal_id));
            return spawned;
        }
        if let Some(mut failover) = failover_cmd {
            if let Some(resolved) = resolve_command(&failover, pane_env) {
                failover.command = resolved;
                return self.do_spawn(failover, quit_cb, terminal_id, pane_env);
            }
        }
        Err(ZellijError::CommandNotFound {
            terminal_id,
            command: cmd.command.to_string_lossy().to_string(),
        })
        .context("failed to spawn terminal")
    }

    pub fn set_terminal_size(
        &self,
        terminal_id: u32,
        cols: u16,
        rows: u16,
        _width_in_pixels: Option<u16>,
        _height_in_pixels: Option<u16>,
    ) -> Result<()> {
        let err_context = || {
            format!(
                "failed to set terminal {} to size ({}, {})",
                terminal_id, cols, rows
            )
        };

        match self
            .terminals
            .lock()
            .to_anyhow()
            .with_context(err_context)?
            .get(&terminal_id)
        {
            Some(Some(term)) => {
                if cols > 0 && rows > 0 {
                    if let Some(Err(e)) = term.pty.as_ref().map(|pty| pty.resize(cols, rows)) {
                        Err::<(), _>(anyhow!("resizing the pseudo console failed: {}", e))
                            .with_context(err_context)
                            .non_fatal();
                    }
                }
            },
            _ => {
                Err::<(), _>(anyhow!("no ConPTY terminal found for id {}", terminal_id))
                    .with_context(err_context)
                    .non_fatal();
            },
        }
        Ok(())
    }

    pub fn write_to_tty_stdin(&self, terminal_id: u32, buf: &[u8]) -> Result<usize> {
        let err_context = || format!("failed to write to stdin of terminal {}", terminal_id);

        match self
            .terminals
            .lock()
            .to_anyhow()
            .with_context(err_context)?
            .get(&terminal_id)
        {
            Some(Some(term)) => {
                let mut written: u32 = 0;
                let ok = unsafe {
                    WriteFile(
                        term.input_write_handle,
                        buf.as_ptr(),
                        buf.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    Err(io::Error::last_os_error()).with_context(err_context)
                } else {
                    Ok(written as usize)
                }
            },
            _ => Err(anyhow!("no ConPTY terminal found for id {}", terminal_id))
                .with_context(err_context),
        }
    }

    pub fn tcdrain(&self, terminal_id: u32) -> Result<()> {
        let err_context = || format!("failed to drain terminal {}", terminal_id);

        match self
            .terminals
            .lock()
            .to_anyhow()
            .with_context(err_context)?
            .get(&terminal_id)
        {
            Some(Some(term)) => {
                let ok = unsafe { FlushFileBuffers(term.input_write_handle) };
                if ok == 0 {
                    // FlushFileBuffers can legitimately fail on pipe handles
                    // (ERROR_INVALID_FUNCTION) — treat as non-fatal.
                    let e = io::Error::last_os_error();
                    log::debug!("FlushFileBuffers on terminal {}: {}", terminal_id, e);
                }
                Ok(())
            },
            _ => Err(anyhow!("no ConPTY terminal found for id {}", terminal_id))
                .with_context(err_context),
        }
    }

    pub fn kill(&self, pid: u32) -> Result<()> {
        terminate_process(pid).with_context(|| format!("failed to kill pid {}", pid))?;
        Ok(())
    }

    pub fn force_kill(&self, pid: u32) -> Result<()> {
        terminate_process(pid).with_context(|| format!("failed to force-kill pid {}", pid))?;
        Ok(())
    }

    pub fn send_sigint(&self, pid: u32) -> Result<()> {
        let ok = unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, pid) };
        if ok != 0 {
            Ok(())
        } else {
            terminate_process(pid)
                .with_context(|| format!("failed to send SIGINT to pid {}", pid))?;
            Ok(())
        }
    }

    // --- handoff (see `crate::handoff`) ---

    /// The terminals whose program runs.
    pub fn running_terminals(&self) -> HashSet<u32> {
        self.terminals
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, terminal)| {
                terminal.as_ref().map_or(false, |terminal| unsafe {
                    WaitForSingleObject(terminal.child, 0) == WAIT_TIMEOUT
                })
            })
            .map(|(terminal_id, _)| *terminal_id)
            .collect()
    }

    /// Stops the console hosts, so that they write nothing more, and waits until what they wrote
    /// was read.
    pub fn suspend_terminals(&self) -> Result<()> {
        const QUIET: Duration = Duration::from_millis(100);
        for terminal in self.terminals.lock().unwrap().values().flatten() {
            if let Some(pty) = &terminal.pty {
                let [_, _, host] = pty.handles()?;
                let status = unsafe { NtSuspendProcess(host) };
                if status < 0 {
                    bail!("could not suspend a console host (0x{:08x})", status);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let unread = self
                .terminals
                .lock()
                .unwrap()
                .values()
                .flatten()
                .any(|terminal| unread_bytes(terminal.output_read_handle) > 0);
            if !unread && crate::terminal_bytes::quiet_for() >= QUIET {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("the output of the panes could not be read in time");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets the console hosts go on, but for those of the terminals `except`.
    pub fn resume_terminals(&self, except: &HashSet<u32>) {
        for (terminal_id, terminal) in self.terminals.lock().unwrap().iter() {
            let Some(terminal) = terminal.as_ref().filter(|_| !except.contains(terminal_id)) else {
                continue;
            };
            if let Some(Ok([_, _, host])) = terminal.pty.as_ref().map(|pty| pty.handles()) {
                unsafe { NtResumeProcess(host) };
            }
        }
    }

    /// Gives the process `target` handles to those of `terminal_ids` that run.
    pub fn give_terminals(
        &self,
        target: u64,
        terminal_ids: &HashSet<u32>,
    ) -> Result<Vec<TerminalHandles>> {
        let give = |handle| duplicate(handle, Some(target as HANDLE)).map(|h| h as u64);
        let running = self.running_terminals();
        let mut given = vec![];
        for (terminal_id, terminal) in self.terminals.lock().unwrap().iter() {
            let given_away = running.contains(terminal_id) && terminal_ids.contains(terminal_id);
            let Some(terminal) = terminal.as_ref().filter(|_| given_away) else {
                continue;
            };
            let Some(pty) = &terminal.pty else {
                continue;
            };
            let [signal, reference, host] = pty.handles()?;
            given.push(TerminalHandles {
                terminal_id: *terminal_id,
                child_pid: terminal.child_pid,
                child: give(terminal.child)?,
                signal: give(signal)?,
                reference: give(reference)?,
                host: give(host)?,
                input: give(terminal.input_write_handle)?,
                output: give(terminal.output_read_handle)?,
            });
        }
        Ok(given)
    }

    /// The terminal another server gave this one.
    fn given_terminal(handles: &TerminalHandles) -> ConPtyTerminal {
        let host = handles.host as HANDLE;
        let terminal = ConPtyTerminal {
            pty: Some(PseudoConsole::from_handles([
                handles.signal as HANDLE,
                handles.reference as HANDLE,
                host,
            ])),
            input_write_handle: handles.input as HANDLE,
            child: handles.child as HANDLE,
            child_pid: handles.child_pid,
            output_read_handle: handles.output as HANDLE,
        };
        // (it was suspended by the server that had it)
        unsafe { NtResumeProcess(host) };
        terminal
    }

    pub fn close_given_terminal(&self, handles: TerminalHandles) {
        drop(Self::given_terminal(&handles));
    }

    pub fn adopt_terminal(
        &self,
        handles: TerminalHandles,
        cmd: RunCommand,
        quit_cb: Box<dyn Fn(PaneId, Option<i32>, RunCommand) + Send>,
    ) -> Result<(Box<dyn AsyncReader>, u32)> {
        let terminal_id = handles.terminal_id;
        let child_pid = handles.child_pid;
        let terminal = Self::given_terminal(&handles);
        let process_handle = duplicate(terminal.child, None)?;
        let output = duplicate(terminal.output_read_handle, None)?;
        let output = unsafe { OwnedHandle::from_raw_handle(output) };
        let reader = TakenOverReader::new(output, terminal_id)?;
        self.terminals
            .lock()
            .unwrap()
            .insert(terminal_id, Some(terminal));
        monitor_exit(process_handle, terminal_id, cmd, quit_cb);
        Ok((Box::new(reader), child_pid))
    }

    pub fn start_terminal_ids_at(&self, terminal_id: u32) {
        self.next_terminal_id_counter
            .fetch_max(terminal_id, Ordering::Relaxed);
    }

    pub fn reserve_terminal_id(&self, terminal_id: u32) {
        self.terminals.lock().unwrap().insert(terminal_id, None);
    }

    pub fn clear_terminal_id(&self, terminal_id: u32) {
        self.terminals.lock().unwrap().remove(&terminal_id);
    }

    pub fn next_terminal_id(&self) -> Option<u32> {
        Some(
            self.next_terminal_id_counter
                .fetch_add(1, Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cmd(exe: &str, args: &[&str]) -> RunCommand {
        RunCommand {
            command: PathBuf::from(exe),
            args: args.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn plain_arg_is_left_unquoted() {
        let s = build_command_line_string(&cmd("nvim", &["hello"]));
        assert_eq!(s, "\"nvim\" hello");
    }

    #[test]
    fn arg_with_space_is_quoted() {
        let s = build_command_line_string(&cmd("nvim", &["hello world"]));
        assert_eq!(s, "\"nvim\" \"hello world\"");
    }

    // Regression: zellij edit with a Windows backslash path plus a space in
    // the path used to eat every backslash inside the quoted arg. See
    // https://github.com/zellij-org/zellij/issues/5293.
    #[test]
    fn backslash_path_with_space_preserves_backslashes() {
        let path = r"C:\Users\me\Folder With Space\README.md";
        let s = build_command_line_string(&cmd("nvim", &[path]));
        assert_eq!(
            s,
            "\"nvim\" \"C:\\Users\\me\\Folder With Space\\README.md\""
        );
    }

    #[test]
    fn embedded_quote_is_escaped_with_odd_backslashes() {
        // Input arg: a"b (contains a literal quote). It should be emitted
        // as a\"b inside a quoted arg.
        let s = build_command_line_string(&cmd("prog", &["a\"b"]));
        assert_eq!(s, "\"prog\" \"a\\\"b\"");
    }

    #[test]
    fn backslash_before_embedded_quote_gets_doubled() {
        // Input arg: a\"b — one literal backslash, then a literal quote.
        // Must emit 3 backslashes then a quote so CommandLineToArgvW parses
        // back to a\"b.
        let s = build_command_line_string(&cmd("prog", &["a\\\"b c"]));
        assert_eq!(s, "\"prog\" \"a\\\\\\\"b c\"");
    }

    #[test]
    fn trailing_backslash_before_closing_quote_gets_doubled() {
        // "path with space\" would let the trailing backslash escape the
        // closing quote. The trailing backslash must be doubled.
        let s = build_command_line_string(&cmd("prog", &["C:\\my path\\"]));
        assert_eq!(s, "\"prog\" \"C:\\my path\\\\\"");
    }

    fn os(value: &str) -> Option<OsString> {
        Some(OsString::from(value))
    }

    #[test]
    fn conpty_override_system_uses_kernel32() {
        assert_eq!(
            conpty_source(os("system"), None, None),
            ConptySource::System
        );
        assert_eq!(
            conpty_source(os("SYSTEM"), None, None),
            ConptySource::System
        );
    }

    #[test]
    fn conpty_override_path_is_used_instead_of_searching() {
        assert_eq!(
            conpty_source(
                os(r"C:\tools\conpty\conpty.dll"),
                Some(PathBuf::from(r"C:\zellij")),
                os(r"C:\Program Files\WezTerm"),
            ),
            ConptySource::Explicit(PathBuf::from(r"C:\tools\conpty\conpty.dll"))
        );
    }

    #[test]
    fn empty_conpty_override_is_ignored() {
        assert_eq!(
            conpty_source(os(""), Some(PathBuf::from(r"C:\zellij")), None),
            ConptySource::Search(vec![PathBuf::from(r"C:\zellij")])
        );
    }

    // Loading conpty.dll by bare name would also look in the current
    // directory. The search must only cover zellij's folder and absolute
    // PATH entries.
    #[test]
    fn conpty_search_covers_zellij_folder_then_absolute_path_entries() {
        let source = conpty_source(
            None,
            Some(PathBuf::from(r"C:\zellij")),
            os(r"C:\Program Files\WezTerm;.;bin;;\rooted;C:\zellij;C:\Windows"),
        );
        assert_eq!(
            source,
            ConptySource::Search(vec![
                PathBuf::from(r"C:\zellij"),
                PathBuf::from(r"C:\Program Files\WezTerm"),
                PathBuf::from(r"C:\Windows"),
            ])
        );
    }

    #[test]
    fn missing_conpty_dll_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(conpty_dll_problem(&dir.path().join(CONPTY_DLL_NAME)).is_some());
    }

    // Without OpenConsole.exe beside it, conpty.dll quietly uses the system
    // console host, which drops the same sequences as kernel32.
    #[test]
    fn conpty_dll_needs_open_console_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let dll = dir.path().join(CONPTY_DLL_NAME);
        std::fs::write(&dll, b"").unwrap();
        let problem = conpty_dll_problem(&dll).unwrap();
        assert!(problem.contains(OPEN_CONSOLE_EXE_NAME), "{}", problem);

        std::fs::write(dir.path().join(OPEN_CONSOLE_EXE_NAME), b"").unwrap();
        assert_eq!(conpty_dll_problem(&dll), None);
    }
}
