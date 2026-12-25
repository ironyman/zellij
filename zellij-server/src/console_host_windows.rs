//! Pseudo consoles for panes on Windows, and the choice of console host behind them.
//!
//! Every pane runs under a console host process that translates between the Windows console
//! API and VT sequences. The host that ships with Windows (`conhost.exe`, used by
//! `kernel32!CreatePseudoConsole`) answers some terminal queries itself instead of forwarding
//! them to us: it replies to DA1 with its own attributes (no Sixel), and drops the DCS/APC
//! replies to XTVERSION and kitty graphics queries. Programs inside panes (eg. yazi) then can't
//! detect what Zellij supports and fall back to text-only image previews.
//!
//! `OpenConsole.exe`, the newer open source build of the same host that Windows Terminal ships,
//! passes these through. Microsoft's `conpty.dll` that normally launches it isn't part of the
//! Windows Terminal package, so we launch `OpenConsole.exe` ourselves the same way `conpty.dll`
//! does (a port of `src/winconpty/winconpty.cpp` from microsoft/terminal, MIT licensed). That
//! handshake isn't a documented API, so any failure falls back to the system `conhost.exe`.
//!
//! The host is chosen with the `windows_console_host` option, see [`ConsoleHost`].

use std::{
    ffi::OsStr,
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::NtOpenFile;
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, SetHandleInformation, DUPLICATE_SAME_ACCESS, ERROR_SUCCESS,
    HANDLE, HANDLE_FLAG_INHERIT, S_OK, UNICODE_STRING,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::Storage::Packaging::Appx::{
    GetPackagePathByFullName, GetPackagesByPackageFamily,
};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetProcessId,
    InitializeProcThreadAttributeList, UpdateProcThreadAttribute, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

use zellij_utils::consts::ZELLIJ_CACHE_DIR;

use crate::os_input_output_windows::conpty_api;

// ---------------------------------------------------------------------------
// Setting
// ---------------------------------------------------------------------------

/// Value of the `windows_console_host` option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleHost {
    /// A `conpty.dll` found by the conpty.dll loader (`ZELLIJ_CONPTY_DLL` or next to zellij.exe)
    /// if there is one, then `bundled` in builds that include it, then `openconsole`, then a
    /// `conpty.dll` in a folder on PATH (it belongs to another app and may be old), otherwise
    /// `conhost`.
    Auto,
    /// The `OpenConsole.exe` of the installed Windows Terminal.
    OpenConsole,
    /// The console host that ships with Windows.
    Conhost,
    /// The `conpty.dll` + `OpenConsole.exe` embedded in `bundled_conpty` builds.
    Bundled,
    /// A specific `OpenConsole.exe`.
    Path(PathBuf),
}

impl ConsoleHost {
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return ConsoleHost::Auto;
        };
        match value.to_ascii_lowercase().as_str() {
            "auto" => ConsoleHost::Auto,
            "openconsole" | "windows-terminal" => ConsoleHost::OpenConsole,
            "conhost" | "system" => ConsoleHost::Conhost,
            "bundled" => ConsoleHost::Bundled,
            _ => ConsoleHost::Path(PathBuf::from(value)),
        }
    }
}

static CONSOLE_HOST: RwLock<ConsoleHost> = RwLock::new(ConsoleHost::Auto);

/// Set the console host used for panes created from now on.
pub fn set_console_host(value: Option<&str>) {
    let host = ConsoleHost::parse(value);
    let mut current = CONSOLE_HOST.write().unwrap_or_else(|e| e.into_inner());
    if *current != host {
        log::info!("Console host for new panes: {:?}", host);
        *current = host;
    }
}

fn console_host() -> ConsoleHost {
    CONSOLE_HOST
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

// ---------------------------------------------------------------------------
// PseudoConsole
// ---------------------------------------------------------------------------

/// The pseudo console state `conpty.dll` and kernel32 hand out as an `HPCON`. Its layout is
/// what `CreateProcess` reads for `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`, so it must not change.
#[repr(C)]
struct OwnPseudoConsole {
    signal: HANDLE,
    reference: HANDLE,
    process: HANDLE,
}

enum Kind {
    System(HPCON),
    /// From a `conpty.dll` found by `os_input_output_windows::conpty_api` (`ZELLIJ_CONPTY_DLL`,
    /// next to zellij.exe, or on PATH).
    Dll(HPCON),
    #[cfg(feature = "bundled_conpty")]
    Bundled(HPCON),
    Own(Box<OwnPseudoConsole>),
}

/// A pseudo console for one pane. Closed on drop.
pub(crate) struct PseudoConsole {
    kind: Kind,
}

// The contained handles are OS handles, which are safe to use from any thread.
unsafe impl Send for PseudoConsole {}
unsafe impl Sync for PseudoConsole {}

impl PseudoConsole {
    /// Create a pseudo console with the configured console host, falling back to the system
    /// one if that fails.
    pub fn create(cols: u16, rows: u16, input: HANDLE, output: HANDLE) -> io::Result<Self> {
        match console_host() {
            ConsoleHost::Conhost => {},
            ConsoleHost::Auto => {
                if !conpty_api().from_path {
                    if let Some(pty) = Self::create_with_conpty_dll(cols, rows, input, output) {
                        return Ok(pty);
                    }
                }
                #[cfg(feature = "bundled_conpty")]
                if let Some(pty) = Self::create_bundled(cols, rows, input, output) {
                    return Ok(pty);
                }
                if let Some(pty) =
                    Self::create_with_installed_openconsole(cols, rows, input, output)
                {
                    return Ok(pty);
                }
                // (a conpty.dll on PATH, eg. WezTerm's: maybe old, but newer than conhost)
                if let Some(pty) = Self::create_with_conpty_dll(cols, rows, input, output) {
                    return Ok(pty);
                }
            },
            ConsoleHost::OpenConsole => {
                if let Some(pty) =
                    Self::create_with_installed_openconsole(cols, rows, input, output)
                {
                    return Ok(pty);
                }
            },
            ConsoleHost::Bundled => {
                #[cfg(feature = "bundled_conpty")]
                if let Some(pty) = Self::create_bundled(cols, rows, input, output) {
                    return Ok(pty);
                }
                #[cfg(not(feature = "bundled_conpty"))]
                log::warn!(
                    "windows_console_host \"bundled\" needs a build with the bundled_conpty \
                     feature, using conhost"
                );
            },
            ConsoleHost::Path(exe) => match Self::create_own(&exe, cols, rows, input, output) {
                Ok(pty) => return Ok(pty),
                Err(e) => log::warn!(
                    "Failed to start console host {}: {}, using conhost",
                    exe.display(),
                    e
                ),
            },
        }
        Self::create_system(cols, rows, input, output)
    }

    /// The system console host (`conhost.exe` via kernel32).
    pub fn create_system(cols: u16, rows: u16, input: HANDLE, output: HANDLE) -> io::Result<Self> {
        let mut hpcon: HPCON = 0;
        let hr = unsafe { CreatePseudoConsole(coord(cols, rows), input, output, 0, &mut hpcon) };
        if hr != S_OK {
            return Err(io::Error::from_raw_os_error(hr));
        }
        Ok(PseudoConsole {
            kind: Kind::System(hpcon),
        })
    }

    /// Its signal pipe, reference and console host process. The pseudo consoles of kernel32 and
    /// `conpty.dll` are laid out like ours.
    pub fn handles(&self) -> io::Result<[HANDLE; 3]> {
        let pty = self.hpcon() as *const OwnPseudoConsole;
        let (signal, reference, process) =
            unsafe { ((*pty).signal, (*pty).reference, (*pty).process) };
        if unsafe { GetProcessId(process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok([signal, reference, process])
    }

    /// The pseudo console with these `handles` (made by another process, see `handoff`).
    pub fn from_handles([signal, reference, process]: [HANDLE; 3]) -> Self {
        PseudoConsole {
            kind: Kind::Own(Box::new(OwnPseudoConsole {
                signal,
                reference,
                process,
            })),
        }
    }

    pub fn is_system(&self) -> bool {
        matches!(self.kind, Kind::System(_))
    }

    /// The value to pass for `PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE`.
    pub fn hpcon(&self) -> HPCON {
        match &self.kind {
            Kind::System(hpcon) => *hpcon,
            Kind::Dll(hpcon) => *hpcon,
            #[cfg(feature = "bundled_conpty")]
            Kind::Bundled(hpcon) => *hpcon,
            Kind::Own(pty) => &**pty as *const OwnPseudoConsole as HPCON,
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let hr = match &self.kind {
            Kind::System(hpcon) => unsafe { ResizePseudoConsole(*hpcon, coord(cols, rows)) },
            Kind::Dll(hpcon) => unsafe { (conpty_api().resize)(*hpcon, coord(cols, rows)) },
            #[cfg(feature = "bundled_conpty")]
            Kind::Bundled(hpcon) => unsafe { (bundled::api()?.resize)(*hpcon, coord(cols, rows)) },
            Kind::Own(pty) => {
                // PTY_SIGNAL_RESIZE_WINDOW followed by the new size, see
                // src/host/PtySignalInputThread.hpp in microsoft/terminal.
                const PTY_SIGNAL_RESIZE_WINDOW: u16 = 8;
                let packet: [u16; 3] = [PTY_SIGNAL_RESIZE_WINDOW, cols, rows];
                let mut written = 0;
                let ok = unsafe {
                    WriteFile(
                        pty.signal,
                        packet.as_ptr().cast(),
                        std::mem::size_of_val(&packet) as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                S_OK
            },
        };
        if hr == S_OK {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(hr))
        }
    }

    /// A `conpty.dll` the user put in place (see `conpty_api`), if there is one.
    fn create_with_conpty_dll(cols: u16, rows: u16, input: HANDLE, output: HANDLE) -> Option<Self> {
        let api = conpty_api();
        if !api.from_dll {
            return None;
        }
        let mut hpcon: HPCON = 0;
        let hr = unsafe { (api.create)(coord(cols, rows), input, output, 0, &mut hpcon) };
        if hr != S_OK {
            log::warn!(
                "Failed to create a pseudo console with conpty.dll: HRESULT 0x{:08x}",
                hr
            );
            return None;
        }
        Some(PseudoConsole {
            kind: Kind::Dll(hpcon),
        })
    }

    fn create_with_installed_openconsole(
        cols: u16,
        rows: u16,
        input: HANDLE,
        output: HANDLE,
    ) -> Option<Self> {
        let exe = installed_openconsole()?;
        match Self::create_own(&exe, cols, rows, input, output) {
            Ok(pty) => Some(pty),
            Err(e) => {
                log::warn!(
                    "Failed to start console host {}: {}, using conhost",
                    exe.display(),
                    e
                );
                None
            },
        }
    }

    /// Start `exe` as a headless console host, the way `conpty.dll` does.
    fn create_own(
        exe: &Path,
        cols: u16,
        rows: u16,
        input: HANDLE,
        output: HANDLE,
    ) -> io::Result<Self> {
        if !exe.is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such file"));
        }

        // The console server the host serves, and the signal pipe we resize and close it with.
        let server = Handle(nt_open(r"\Device\ConDrv\Server", 0, GENERIC_ALL, true, 0)?);
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let (mut signal_host_side, mut signal_our_side) =
            (std::ptr::null_mut(), std::ptr::null_mut());
        if unsafe { CreatePipe(&mut signal_host_side, &mut signal_our_side, &sa, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let signal_host_side = Handle(signal_host_side);
        let signal_our_side = Handle(signal_our_side);
        unsafe { SetHandleInformation(signal_our_side.0, HANDLE_FLAG_INHERIT, 0) };
        // Only inheritable handles can go in the handle list, and the pane's pipes aren't.
        let input = Handle(duplicate_inheritable(input)?);
        let output = Handle(duplicate_inheritable(output)?);

        let mut cmd_line = to_wide(&format!(
            "\"{}\" --headless --width {} --height {} --signal 0x{:x} --server 0x{:x}",
            exe.display(),
            cols,
            rows,
            signal_host_side.0 as usize,
            server.0 as usize,
        ));

        // Pass on only the handles the host needs.
        let inherited = [server.0, input.0, output.0, signal_host_side.0];
        let mut attr_size: usize = 0;
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attr_size) };
        let mut attr_buf = vec![0u8; attr_size];
        let attr_list = attr_buf.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _attr_guard = AttrListGuard(attr_list);
        if unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inherited.as_ptr().cast(),
                std::mem::size_of_val(&inherited),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = input.0;
        si.StartupInfo.hStdOutput = output.0;
        si.StartupInfo.hStdError = output.0;
        si.lpAttributeList = attr_list;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe {
            CreateProcessW(
                std::ptr::null(),
                cmd_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1, // inherit the handles in the list
                EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                std::ptr::null(),
                &si.StartupInfo,
                &mut pi,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        unsafe { CloseHandle(pi.hThread) };
        let process = Handle(pi.hProcess);

        // The reference keeps the host alive until the pseudo console is closed, and is what
        // CreateProcess attaches the pane's process through.
        let reference = Handle(nt_open(
            r"\Reference",
            server.0 as isize,
            GENERIC_READ | GENERIC_WRITE | SYNCHRONIZE,
            false,
            FILE_SYNCHRONOUS_IO_NONALERT,
        )?);

        Ok(PseudoConsole {
            kind: Kind::Own(Box::new(OwnPseudoConsole {
                signal: signal_our_side.into_raw(),
                reference: reference.into_raw(),
                process: process.into_raw(),
            })),
        })
    }

    #[cfg(feature = "bundled_conpty")]
    fn create_bundled(cols: u16, rows: u16, input: HANDLE, output: HANDLE) -> Option<Self> {
        let api = bundled::api().ok()?;
        let mut hpcon: HPCON = 0;
        let hr = unsafe { (api.create)(coord(cols, rows), input, output, 0, &mut hpcon) };
        if hr != S_OK {
            log::warn!("Bundled ConPTY failed: HRESULT 0x{:08x}", hr);
            return None;
        }
        Some(PseudoConsole {
            kind: Kind::Bundled(hpcon),
        })
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        match &self.kind {
            Kind::System(hpcon) => unsafe { ClosePseudoConsole(*hpcon) },
            Kind::Dll(hpcon) => unsafe { (conpty_api().close)(*hpcon) },
            #[cfg(feature = "bundled_conpty")]
            Kind::Bundled(hpcon) => {
                if let Ok(api) = bundled::api() {
                    unsafe { (api.close)(*hpcon) }
                }
            },
            Kind::Own(pty) => unsafe {
                // Breaking the signal pipe makes the host tear itself down; the reference
                // keeps it alive until it's closed too. Unlike older kernel32 versions we
                // don't wait for the host to exit, so this can't block on a full output pipe.
                CloseHandle(pty.signal);
                CloseHandle(pty.reference);
                CloseHandle(pty.process);
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Finding Windows Terminal's OpenConsole.exe
// ---------------------------------------------------------------------------

const WINDOWS_TERMINAL_FAMILIES: &[&str] = &[
    "Microsoft.WindowsTerminal_8wekyb3d8bbwe",
    "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe",
    "Microsoft.WindowsTerminalCanary_8wekyb3d8bbwe",
];

/// A runnable copy of the installed Windows Terminal's `OpenConsole.exe`.
///
/// Windows doesn't let other programs start executables inside a Store package's install folder
/// (`C:\Program Files\WindowsApps\...`) unless the package declares them as entry points, which
/// `OpenConsole.exe` isn't: `CreateProcess` fails with "Access is denied". Reading it is allowed
/// and it only depends on system DLLs, so we run a copy kept in the cache folder, one per
/// Windows Terminal version.
///
/// The path of Windows Terminal's file is cached in memory and on disk, and looked up again when
/// that file is gone (eg. Windows Terminal updated, which changes its install folder), so the
/// copy follows Windows Terminal updates.
fn installed_openconsole() -> Option<PathBuf> {
    static CACHE: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((source, runnable)) = cache.as_ref() {
        if source.is_file() && runnable.is_file() {
            return Some(runnable.clone());
        }
    }
    *cache = None;

    let cache_file = ZELLIJ_CACHE_DIR.join("openconsole_path");
    let from_disk = std::fs::read_to_string(&cache_file)
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_file());
    let source = match from_disk {
        Some(source) => source,
        None => {
            let found = find_windows_terminal_openconsole();
            match &found {
                Some(source) => {
                    log::info!("Found OpenConsole.exe at {}", source.display());
                    let _ = std::fs::create_dir_all(&*ZELLIJ_CACHE_DIR);
                    if let Err(e) = std::fs::write(&cache_file, source.to_string_lossy().as_bytes())
                    {
                        log::warn!("Failed to cache the OpenConsole.exe path: {}", e);
                    }
                },
                None => {
                    log::info!("Windows Terminal's OpenConsole.exe not found, using conhost");
                    let _ = std::fs::remove_file(&cache_file);
                },
            }
            found?
        },
    };
    let runnable = match runnable_copy(&source) {
        Ok(runnable) => runnable,
        Err(e) => {
            log::warn!(
                "Failed to copy {} to the cache folder: {}, using conhost",
                source.display(),
                e
            );
            return None;
        },
    };
    *cache = Some((source, runnable.clone()));
    Some(runnable)
}

/// `<cache>/openconsole/<package folder name>/OpenConsole.exe`, copied from `source` if needed.
/// Copies for other versions are removed when they're no longer in use.
fn runnable_copy(source: &Path) -> io::Result<PathBuf> {
    let version_dir_name = source
        .parent()
        .and_then(|dir| dir.file_name())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no package folder"))?;
    let copies_dir = ZELLIJ_CACHE_DIR.join("openconsole");
    let version_dir = copies_dir.join(version_dir_name);
    let runnable = version_dir.join("OpenConsole.exe");
    let up_to_date = match (std::fs::metadata(&runnable), std::fs::metadata(source)) {
        (Ok(copy), Ok(original)) => copy.len() == original.len(),
        _ => false,
    };
    if !up_to_date {
        std::fs::create_dir_all(&version_dir)?;
        // Copy under a temporary name so a concurrent server never runs a partial file.
        let partial = version_dir.join(format!("OpenConsole.exe.{}.partial", std::process::id()));
        std::fs::copy(source, &partial)?;
        if let Err(e) = std::fs::rename(&partial, &runnable) {
            let _ = std::fs::remove_file(&partial);
            if !runnable.is_file() {
                return Err(e);
            }
        }
        log::info!("Copied OpenConsole.exe to {}", runnable.display());
        if let Ok(entries) = std::fs::read_dir(&copies_dir) {
            for entry in entries.flatten() {
                if entry.file_name() != version_dir_name {
                    // fails while a pane still runs that version, it's retried next update
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
    }
    Ok(runnable)
}

fn find_windows_terminal_openconsole() -> Option<PathBuf> {
    for family in WINDOWS_TERMINAL_FAMILIES {
        let mut candidates: Vec<(Vec<u32>, PathBuf)> = package_full_names(family)
            .into_iter()
            .filter_map(|full_name| {
                let exe = package_path(&full_name)?.join("OpenConsole.exe");
                exe.is_file().then(|| (package_version(&full_name), exe))
            })
            .collect();
        candidates.sort();
        if let Some((_, exe)) = candidates.pop() {
            return Some(exe);
        }
    }
    None
}

fn package_full_names(family: &str) -> Vec<String> {
    let family = to_wide(family);
    let (mut count, mut buffer_len) = (0u32, 0u32);
    unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            std::ptr::null_mut(),
            &mut buffer_len,
            std::ptr::null_mut(),
        )
    };
    if count == 0 || buffer_len == 0 {
        return vec![];
    }
    let mut names = vec![std::ptr::null_mut::<u16>(); count as usize];
    let mut buffer = vec![0u16; buffer_len as usize];
    let result = unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut buffer_len,
            buffer.as_mut_ptr(),
        )
    };
    if result != ERROR_SUCCESS {
        return vec![];
    }
    names
        .iter()
        .take(count as usize)
        .filter(|p| !p.is_null())
        .map(|&p| unsafe { from_wide_ptr(p) })
        .collect()
}

fn package_path(full_name: &str) -> Option<PathBuf> {
    let full_name = to_wide(full_name);
    let mut len = 0u32;
    unsafe { GetPackagePathByFullName(full_name.as_ptr(), &mut len, std::ptr::null_mut()) };
    if len == 0 {
        return None;
    }
    let mut buffer = vec![0u16; len as usize];
    let result =
        unsafe { GetPackagePathByFullName(full_name.as_ptr(), &mut len, buffer.as_mut_ptr()) };
    (result == ERROR_SUCCESS).then(|| PathBuf::from(unsafe { from_wide_ptr(buffer.as_ptr()) }))
}

/// `Name_1.24.12741.0_x64__publisher` -> `[1, 24, 12741, 0]`
fn package_version(full_name: &str) -> Vec<u32> {
    full_name
        .split('_')
        .nth(1)
        .unwrap_or("")
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

// ---------------------------------------------------------------------------
// Bundled conpty.dll (feature "bundled_conpty")
// ---------------------------------------------------------------------------

#[cfg(feature = "bundled_conpty")]
mod bundled {
    use super::{to_wide, COORD, HANDLE, HPCON};
    use std::{
        io,
        path::{Path, PathBuf},
        sync::OnceLock,
    };
    use windows_sys::core::HRESULT;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
    };
    use zellij_utils::consts::ZELLIJ_CACHE_DIR;

    // Downloaded and verified by build.rs.
    const VERSION: &str = env!("ZELLIJ_CONPTY_VERSION");
    const CONPTY_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/conpty.dll"));
    const OPENCONSOLE_EXE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/OpenConsole.exe"));

    type CreateFn = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> HRESULT;
    type ResizeFn = unsafe extern "system" fn(HPCON, COORD) -> HRESULT;
    type CloseFn = unsafe extern "system" fn(HPCON);

    pub(super) struct Api {
        pub create: CreateFn,
        pub resize: ResizeFn,
        pub close: CloseFn,
    }

    /// The `conpty.dll` embedded in the binary, extracted on first use together with the
    /// `OpenConsole.exe` it starts (it looks for it next to itself) to
    /// `<cache>/conpty/<version>/`. `ZELLIJ_CONPTY_DLL` overrides it with another conpty.dll.
    pub(super) fn api() -> io::Result<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            let path = match std::env::var_os("ZELLIJ_CONPTY_DLL") {
                Some(path) => PathBuf::from(path),
                None => match extract() {
                    Ok(path) => path,
                    Err(e) => {
                        log::warn!("Failed to extract the bundled ConPTY: {}", e);
                        return None;
                    },
                },
            };
            let api = load(&path);
            match &api {
                Some(_) => log::info!("Loaded bundled ConPTY from {}", path.display()),
                None => log::warn!("Failed to load bundled ConPTY from {}", path.display()),
            }
            api
        })
        .as_ref()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "bundled conpty.dll not loaded"))
    }

    /// Writes the embedded files unless identical copies are already there, and returns the
    /// path of conpty.dll.
    fn extract() -> io::Result<PathBuf> {
        let dir = ZELLIJ_CACHE_DIR.join("conpty").join(VERSION);
        std::fs::create_dir_all(&dir)?;
        for (name, bytes) in [
            ("conpty.dll", CONPTY_DLL),
            ("OpenConsole.exe", OPENCONSOLE_EXE),
        ] {
            write_if_changed(&dir.join(name), bytes)?;
        }
        if let Ok(entries) = std::fs::read_dir(dir.parent().unwrap_or(&dir)) {
            for entry in entries.flatten() {
                if entry.file_name() != VERSION {
                    // fails while a session still uses that version, it's retried next time
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        Ok(dir.join("conpty.dll"))
    }

    fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
        if std::fs::read(path).map_or(false, |existing| existing == bytes) {
            return Ok(());
        }
        // Write under a temporary name so a concurrent server never loads a partial file.
        let partial = path.with_extension(format!("{}.partial", std::process::id()));
        std::fs::write(&partial, bytes)?;
        if let Err(e) = std::fs::rename(&partial, path) {
            let _ = std::fs::remove_file(&partial);
            // another server may have just written it (and have it open)
            if !std::fs::read(path).map_or(false, |existing| existing == bytes) {
                return Err(e);
            }
        }
        log::info!("Extracted {}", path.display());
        Ok(())
    }

    fn load(path: &Path) -> Option<Api> {
        let wide_path = to_wide(&path.to_string_lossy());
        let module = unsafe {
            LoadLibraryExW(
                wide_path.as_ptr(),
                std::ptr::null_mut(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        if module.is_null() {
            return None;
        }
        // The module is never freed: the function pointers live for the rest of the process.
        unsafe {
            let create = GetProcAddress(module, b"ConptyCreatePseudoConsole\0".as_ptr())?;
            let resize = GetProcAddress(module, b"ConptyResizePseudoConsole\0".as_ptr())?;
            let close = GetProcAddress(module, b"ConptyClosePseudoConsole\0".as_ptr())?;
            Some(Api {
                create: std::mem::transmute::<_, CreateFn>(create),
                resize: std::mem::transmute::<_, ResizeFn>(resize),
                close: std::mem::transmute::<_, CloseFn>(close),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const OBJ_INHERIT: u32 = 0x0000_0002;
const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;

/// Closes the handle on drop unless taken with `into_raw`.
struct Handle(HANDLE);

impl Handle {
    fn into_raw(self) -> HANDLE {
        let handle = self.0;
        std::mem::forget(self);
        handle
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct AttrListGuard(windows_sys::Win32::System::Threading::LPPROC_THREAD_ATTRIBUTE_LIST);

impl Drop for AttrListGuard {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0) };
    }
}

/// Open a console driver object, like `DeviceHandle::_CreateHandle` in microsoft/terminal.
fn nt_open(
    name: &str,
    parent: isize,
    access: u32,
    inheritable: bool,
    open_options: u32,
) -> io::Result<HANDLE> {
    let wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
    let byte_len = (wide.len() * 2) as u16;
    let unicode = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: wide.as_ptr() as *mut u16,
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent as HANDLE,
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE | if inheritable { OBJ_INHERIT } else { 0 },
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut handle: HANDLE = std::ptr::null_mut();
    let mut io_status = unsafe { std::mem::zeroed() };
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            access,
            &attributes,
            &mut io_status,
            FILE_SHARE_ALL,
            open_options,
        )
    };
    if status < 0 {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("NtOpenFile({}) failed: NTSTATUS 0x{:08x}", name, status),
        ));
    }
    Ok(handle)
}

fn duplicate_inheritable(handle: HANDLE) -> io::Result<HANDLE> {
    let mut duplicate: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            GetCurrentProcess(),
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(duplicate)
}

fn coord(cols: u16, rows: u16) -> COORD {
    COORD {
        X: cols as i16,
        Y: rows as i16,
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn from_wide_ptr(ptr: *const u16) -> String {
    let mut len = 0;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_console_host_values() {
        assert_eq!(ConsoleHost::parse(None), ConsoleHost::Auto);
        assert_eq!(ConsoleHost::parse(Some(" ")), ConsoleHost::Auto);
        assert_eq!(ConsoleHost::parse(Some("Conhost")), ConsoleHost::Conhost);
        assert_eq!(
            ConsoleHost::parse(Some("openconsole")),
            ConsoleHost::OpenConsole
        );
        assert_eq!(ConsoleHost::parse(Some("bundled")), ConsoleHost::Bundled);
        assert_eq!(
            ConsoleHost::parse(Some(r"C:\tools\OpenConsole.exe")),
            ConsoleHost::Path(PathBuf::from(r"C:\tools\OpenConsole.exe"))
        );
    }

    #[test]
    fn orders_package_versions() {
        let old = package_version("Microsoft.WindowsTerminal_1.9.1942.0_x64__8wekyb3d8bbwe");
        let new = package_version("Microsoft.WindowsTerminal_1.24.12741.0_x64__8wekyb3d8bbwe");
        assert!(new > old);
    }
}
