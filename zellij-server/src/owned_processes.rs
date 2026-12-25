//! Processes that a session owns: those a plugin runs (`run_command`) with
//! `OWNED_BY_SESSION_CONTEXT_KEY` in the context, eg. the Zellij Remote bridge. They run for as
//! long as the session does, rather than until they are done:
//!
//! - the plugin gets the first line the process prints as its result (with exit code 0), or what
//!   it came to, if it exits before printing one;
//! - its stdin is kept open, and closed when the session ends - which tells it to end. It then
//!   has `END_TIMEOUT` to exit, or to print `detached` to go on by itself, before it is killed.
//!   (Its stdin closes too when the server is gone without ending the session, eg. it crashed.)
//!
//! When another server takes the session over (see `handoff`), it gets handles to the process and
//! its pipes: the process does not notice.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use zellij_utils::data::Event;

use crate::plugins::{PluginId, PluginInstruction};
use crate::thread_bus::ThreadSenders;
use crate::ClientId;

const END_TIMEOUT: Duration = Duration::from_secs(5);
/// What a process prints, once asked to end, to go on by itself.
const DETACHED: &str = "detached";
/// The most of its stderr kept, for the result of a process that exits before it is ready.
const MAX_STDERR: usize = 64 * 1024;

/// Where the plugin that ran a process gets its result.
pub struct Requester {
    pub senders: ThreadSenders,
    pub plugin_id: PluginId,
    pub client_id: ClientId,
    pub context: BTreeMap<String, String>,
}

impl Requester {
    fn report(self, exit_code: Option<i32>, stdout: Vec<u8>, stderr: Vec<u8>) {
        let _ = self.senders.send_to_plugin(PluginInstruction::Update(vec![(
            Some(self.plugin_id),
            Some(self.client_id),
            Event::RunCommandResult(exit_code, stdout, stderr, self.context),
        )]));
    }
}

/// The processes the session owns: for each, how to tell it the session ends, and how to know it
/// is done with that.
#[derive(Default)]
pub struct OwnedProcesses {
    running: Vec<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

impl OwnedProcesses {
    pub fn start(
        &mut self,
        runtime: &Runtime,
        program: PathBuf,
        args: Vec<String>,
        env_variables: BTreeMap<String, String>,
        cwd: PathBuf,
        requester: Requester,
    ) {
        // (those that ended by themselves)
        self.running.retain(|(end, _)| !end.is_closed());
        let mut command = Command::new(&program);
        command
            .args(&args)
            .envs(env_variables)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // (no console window for it)
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let child = {
            // (spawning registers the child with the runtime)
            let _guard = runtime.enter();
            command.spawn()
        };
        #[cfg_attr(not(windows), allow(unused_variables))]
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                log::error!("Failed to run command: {}", e);
                requester.report(Some(2), vec![], e.to_string().into_bytes());
                return;
            },
        };
        let (end_send, end_receive) = oneshot::channel();
        let (done_send, done_receive) = oneshot::channel();
        #[cfg(windows)]
        let running = handed_over::Running::of(&child, &program);
        runtime.spawn(async move {
            own(child, program, requester, end_receive).await;
            #[cfg(windows)]
            drop(running);
            let _ = done_send.send(());
        });
        self.running.push((end_send, done_receive));
    }

    /// Owns the processes of a session taken over from another server.
    #[cfg(windows)]
    pub fn adopt(&mut self, runtime: &Runtime) {
        for process in handed_over::received() {
            let (end_send, end_receive) = oneshot::channel();
            let (done_send, done_receive) = oneshot::channel();
            runtime.spawn(async move {
                process.own(end_receive).await;
                let _ = done_send.send(());
            });
            self.running.push((end_send, done_receive));
        }
    }

    /// Tells the processes that the session ends, and waits until each is done (or killed).
    pub fn end_all(&mut self, runtime: &Runtime) {
        if self.running.is_empty() {
            return;
        }
        let mut done = vec![];
        for (end, done_receive) in self.running.drain(..) {
            let _ = end.send(());
            done.push(done_receive);
        }
        runtime.block_on(async {
            // (each is killed after END_TIMEOUT, so this is only in case killing hangs)
            let _ = tokio::time::timeout(END_TIMEOUT * 2, async {
                for done_receive in done {
                    let _ = done_receive.await;
                }
            })
            .await;
        });
    }
}

#[cfg(windows)]
pub use handed_over::{give, receive};

/// The handles of an owned process, as valid in the server that takes it over.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcessHandles {
    program: PathBuf,
    process: u64,
    stdin: u64,
    stdout: u64,
    stderr: u64,
}

/// Owned processes going from one server to another.
#[cfg(windows)]
mod handed_over {
    use super::{ProcessHandles, DETACHED, END_TIMEOUT};
    use std::io::{BufRead, BufReader};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::sync::Mutex;
    use tokio::process::Child;
    use tokio::sync::{mpsc, oneshot};
    use windows_sys::Win32::Foundation::{
        DuplicateHandle, GetLastError, DUPLICATE_SAME_ACCESS, ERROR_IO_PENDING, HANDLE,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, TerminateProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

    /// Those that run, by our handles.
    static RUNNING: Mutex<Vec<ProcessHandles>> = Mutex::new(vec![]);
    static RECEIVED: Mutex<Vec<ProcessHandles>> = Mutex::new(vec![]);

    /// A process is among those to hand over for as long as this is there.
    pub(super) struct Running(u64);

    impl Running {
        pub(super) fn of(child: &Child, program: &Path) -> Option<Self> {
            let handles = ProcessHandles {
                program: program.to_owned(),
                process: child.raw_handle()? as u64,
                stdin: child.stdin.as_ref()?.as_raw_handle() as u64,
                stdout: child.stdout.as_ref()?.as_raw_handle() as u64,
                stderr: child.stderr.as_ref()?.as_raw_handle() as u64,
            };
            Some(Self::add(handles))
        }
        fn add(handles: ProcessHandles) -> Self {
            let process = handles.process;
            RUNNING.lock().unwrap().push(handles);
            Running(process)
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.lock().unwrap().retain(|p| p.process != self.0);
        }
    }

    /// Gives the process `target` handles to the running owned processes.
    pub fn give(target: u64) -> Vec<ProcessHandles> {
        let give = |handle: u64| -> std::io::Result<u64> {
            let mut given: HANDLE = std::ptr::null_mut();
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    handle as HANDLE,
                    target as HANDLE,
                    &mut given,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(given as u64)
        };
        let running = RUNNING.lock().unwrap();
        running
            .iter()
            .filter(|p| unsafe { WaitForSingleObject(p.process as HANDLE, 0) } != WAIT_OBJECT_0)
            .filter_map(|p| {
                let given = (|| {
                    Ok::<_, std::io::Error>(ProcessHandles {
                        program: p.program.clone(),
                        process: give(p.process)?,
                        stdin: give(p.stdin)?,
                        stdout: give(p.stdout)?,
                        stderr: give(p.stderr)?,
                    })
                })();
                given
                    .map_err(|e| log::error!("Could not hand {} over: {}", p.program.display(), e))
                    .ok()
            })
            .collect()
    }

    /// Keeps what another server gave this one, for `OwnedProcesses::adopt`.
    pub fn receive(processes: Vec<ProcessHandles>) {
        *RECEIVED.lock().unwrap() = processes;
    }

    pub(super) fn received() -> Vec<ProcessHandles> {
        std::mem::take(&mut *RECEIVED.lock().unwrap())
    }

    /// The end of a pipe the server before this one may still read from as well: a `File` waits
    /// on the pipe itself, which the other's reads (and their end, as that server exits) signal
    /// too, and aborts if its own is not done then. So each read has an event of its own.
    struct SharedPipe(OwnedHandle);

    impl std::io::Read for SharedPipe {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
            if event.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let event = unsafe { OwnedHandle::from_raw_handle(event as _) };
            let pipe = self.0.as_raw_handle() as HANDLE;
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.as_raw_handle() as HANDLE;
            let mut read = 0;
            let done = unsafe {
                ReadFile(
                    pipe,
                    buffer.as_mut_ptr(),
                    buffer.len().min(u32::MAX as usize) as u32,
                    std::ptr::null_mut(),
                    &mut overlapped,
                ) != 0
                    || GetLastError() == ERROR_IO_PENDING
            };
            // (waits for it: the buffer is not touched after this returns)
            let read_some =
                done && unsafe { GetOverlappedResult(pipe, &overlapped, &mut read, 1) } != 0;
            if read_some {
                return Ok(read as usize);
            }
            match std::io::Error::last_os_error() {
                e if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(0),
                e => Err(e),
            }
        }
    }

    impl ProcessHandles {
        /// As `own`, for a process that was started by another server (and said it is ready).
        pub(super) async fn own(self, end: oneshot::Receiver<()>) {
            let running = Running::add(self.clone());
            let owned =
                |handle: u64| unsafe { OwnedHandle::from_raw_handle(handle as HANDLE as _) };
            let process = owned(self.process);
            let stdin = owned(self.stdin);
            let (stdout, stderr) = (owned(self.stdout), owned(self.stderr));
            // (its output is read for as long as it runs, so that it never blocks on a full pipe)
            let (line_send, mut lines) = mpsc::unbounded_channel::<String>();
            let _ = std::thread::Builder::new()
                .name("owned_process_stdout".to_owned())
                .spawn(move || {
                    let mut stdout = BufReader::new(SharedPipe(stdout)).lines();
                    while let Some(Ok(line)) = stdout.next() {
                        let _ = line_send.send(line);
                    }
                });
            let _ = std::thread::Builder::new()
                .name("owned_process_stderr".to_owned())
                .spawn(move || {
                    let mut stderr = SharedPipe(stderr);
                    let _ = std::io::copy(&mut stderr, &mut std::io::sink());
                });
            let (exit_send, mut exited) = oneshot::channel();
            let process = std::sync::Arc::new(process);
            let _ = std::thread::Builder::new()
                .name("owned_process_exit".to_owned())
                .spawn({
                    let process = process.clone();
                    move || {
                        unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, INFINITE) };
                        let _ = exit_send.send(());
                    }
                });
            tokio::select! {
                _ = &mut exited => return,
                _ = end => {},
            }
            // the session ends: closing its stdin tells it to
            drop(running);
            drop(stdin);
            let ended = tokio::time::timeout(END_TIMEOUT, async {
                loop {
                    tokio::select! {
                        _ = &mut exited => return,
                        line = lines.recv() => match line {
                            Some(line) if line.trim() == DETACHED => {
                                log::info!("{} goes on without the session", self.program.display());
                                return;
                            },
                            Some(_) => {},
                            None => {
                                let _ = (&mut exited).await;
                                return;
                            },
                        },
                    }
                }
            })
            .await;
            if ended.is_err() {
                log::warn!(
                    "{} did not end within {:?} of the session ending, killing it",
                    self.program.display(),
                    END_TIMEOUT
                );
                unsafe { TerminateProcess(process.as_raw_handle() as HANDLE, 1) };
            }
        }
    }
}

/// Runs an owned process until it exits, or until the session ends (`end`).
async fn own(
    mut child: Child,
    program: PathBuf,
    requester: Requester,
    mut end: oneshot::Receiver<()>,
) {
    let stdin = child.stdin.take();
    // its output is read for as long as it runs, so that it never blocks on a full pipe
    let (line_send, mut lines) = mpsc::unbounded_channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(async move {
            let mut stdout = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = stdout.next_line().await {
                if line_send.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let stderr = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut kept = vec![];
            let mut buffer = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let room = MAX_STDERR.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..n.min(room)]);
            }
            kept
        })
    });
    // until it is ready
    let mut requester = Some(requester);
    tokio::select! {
        line = lines.recv() => match line {
            Some(line) => {
                if let Some(requester) = requester.take() {
                    requester.report(Some(0), line.into_bytes(), vec![]);
                }
            },
            // (its stdout closed: it is exiting)
            None => {
                let status = child.wait().await.ok();
                let stderr = match stderr {
                    Some(stderr) => stderr.await.unwrap_or_default(),
                    None => vec![],
                };
                if let Some(requester) = requester.take() {
                    requester.report(status.and_then(|s| s.code()), vec![], stderr);
                }
                return;
            },
        },
        status = child.wait() => {
            let status = status.ok();
            let mut stdout = vec![];
            while let Ok(line) = lines.try_recv() {
                stdout.extend_from_slice(line.as_bytes());
                stdout.push(b'\n');
            }
            let stderr = match stderr {
                Some(stderr) => stderr.await.unwrap_or_default(),
                None => vec![],
            };
            if let Some(requester) = requester.take() {
                requester.report(status.and_then(|s| s.code()), stdout, stderr);
            }
            return;
        },
        _ = &mut end => {},
    }
    // until it exits, or the session ends
    if requester.is_none() {
        loop {
            tokio::select! {
                _ = child.wait() => return,
                Some(_) = lines.recv() => {},
                _ = &mut end => break,
            }
        }
    }
    // the session ends: closing its stdin tells it to
    drop(stdin);
    let ended = tokio::time::timeout(END_TIMEOUT, async {
        loop {
            tokio::select! {
                _ = child.wait() => return false,
                line = lines.recv() => match line {
                    Some(line) if line.trim() == DETACHED => return true,
                    Some(_) => {},
                    None => {
                        let _ = child.wait().await;
                        return false;
                    },
                },
            }
        }
    })
    .await;
    match ended {
        Ok(true) => log::info!("{} goes on without the session", program.display()),
        Ok(false) => {},
        Err(_) => {
            log::warn!(
                "{} did not end within {:?} of the session ending, killing it",
                program.display(),
                END_TIMEOUT
            );
            let _ = child.kill().await;
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zellij_utils::channels::{self, ChannelWithContext, Receiver, SenderWithContext};
    use zellij_utils::errors::ErrorContext;

    type PluginReceiver = Receiver<(PluginInstruction, ErrorContext)>;

    /// (handing over is about all the owned processes there are, so the tests take turns)
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn wait_for_turn() -> std::sync::MutexGuard<'static, ()> {
        TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A process that says it is ready, then runs until its stdin closes.
    fn until_stdin_closes() -> (PathBuf, Vec<String>) {
        #[cfg(windows)]
        return (
            "cmd".into(),
            vec!["/C".into(), "echo ready&& sort > nul".into()],
        );
        #[cfg(not(windows))]
        return (
            "sh".into(),
            vec!["-c".into(), "echo ready; cat > /dev/null".into()],
        );
    }

    /// A process that says it is ready, and ignores its stdin closing.
    fn never_ends() -> (PathBuf, Vec<String>) {
        #[cfg(windows)]
        return (
            "cmd".into(),
            vec![
                "/C".into(),
                "echo ready&& ping -n 60 127.0.0.1 > nul".into(),
            ],
        );
        #[cfg(not(windows))]
        return (
            "sh".into(),
            vec!["-c".into(), "echo ready; exec sleep 60 < /dev/null".into()],
        );
    }

    fn requester() -> (Requester, PluginReceiver) {
        let (to_plugin, plugin_receiver): ChannelWithContext<PluginInstruction> =
            channels::unbounded();
        let senders = ThreadSenders {
            to_plugin: Some(SenderWithContext::new(to_plugin)),
            ..Default::default()
        };
        let mut context = BTreeMap::new();
        context.insert("key".to_owned(), "value".to_owned());
        let requester = Requester {
            senders,
            plugin_id: 1,
            client_id: 1,
            context,
        };
        (requester, plugin_receiver)
    }

    /// The result the plugin got: the exit code and stdout.
    fn result(receiver: &PluginReceiver) -> (Option<i32>, String) {
        let (instruction, _) = receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("a result");
        match instruction {
            PluginInstruction::Update(mut updates) => match updates.pop() {
                Some((_, _, Event::RunCommandResult(exit_code, stdout, _, context))) => {
                    assert_eq!(context.get("key").map(String::as_str), Some("value"));
                    (
                        exit_code,
                        String::from_utf8_lossy(&stdout).trim().to_owned(),
                    )
                },
                other => panic!("unexpected update {:?}", other.map(|u| u.2)),
            },
            _ => panic!("unexpected instruction"),
        }
    }

    #[test]
    fn an_owned_process_is_ready_once_it_prints_and_ends_with_the_session() {
        let _turn = wait_for_turn();
        let runtime = crate::global_async_runtime::get_tokio_runtime();
        let mut owned = OwnedProcesses::default();
        let (requester, receiver) = requester();
        let (program, args) = until_stdin_closes();
        owned.start(
            runtime,
            program,
            args,
            BTreeMap::new(),
            std::env::temp_dir(),
            requester,
        );
        assert_eq!(result(&receiver), (Some(0), "ready".to_owned()));
        let started = std::time::Instant::now();
        owned.end_all(runtime);
        // (it ended when its stdin closed, well before it would have been killed)
        assert!(started.elapsed() < END_TIMEOUT);
    }

    #[cfg(windows)]
    #[test]
    fn an_owned_process_handed_to_another_server_ends_with_the_session_there() {
        let _turn = wait_for_turn();
        let runtime = crate::global_async_runtime::get_tokio_runtime();
        let mut before = OwnedProcesses::default();
        let (requester, receiver) = requester();
        let (program, args) = until_stdin_closes();
        before.start(
            runtime,
            program,
            args,
            BTreeMap::new(),
            std::env::temp_dir(),
            requester,
        );
        assert_eq!(result(&receiver), (Some(0), "ready".to_owned()));
        let this_process =
            unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() } as u64;
        receive(give(this_process));
        let mut after = OwnedProcesses::default();
        after.adopt(runtime);
        assert!(!after.running.is_empty());
        // the server that had it lets go: it goes on, as its stdin is still open
        for (end, _) in before.running.drain(..) {
            let _ = end.send(());
        }
        std::thread::sleep(Duration::from_millis(500));
        assert!(after.running.iter().any(|(end, _)| !end.is_closed()));
        let started = std::time::Instant::now();
        after.end_all(runtime);
        assert!(started.elapsed() < END_TIMEOUT);
    }

    /// Not a test by itself: the processes of the next one, which has this run as each of them.
    #[cfg(windows)]
    #[test]
    fn role_in_a_handover() {
        use std::io::{BufRead, Read, Write};
        use std::os::windows::io::AsRawHandle;
        const ROLE: &str = "ZELLIJ_TEST_HANDOVER_ROLE";
        let Ok(role) = std::env::var(ROLE) else {
            return;
        };
        let this_test = |role: &str| {
            let args: Vec<String> = ["--exact", "owned_processes::tests::role_in_a_handover"]
                .into_iter()
                .chain(["--nocapture", "--test-threads=1"])
                .map(String::from)
                .collect();
            let env = BTreeMap::from([(ROLE.to_owned(), role.to_owned())]);
            (std::env::current_exe().unwrap(), args, env)
        };
        let folder = PathBuf::from(std::env::var("ZELLIJ_TEST_HANDOVER_FOLDER").unwrap());
        let runtime = crate::global_async_runtime::get_tokio_runtime();
        let mut owned = OwnedProcesses::default();
        match role.as_str() {
            // prints all the time, until its stdin closes
            "owned" => {
                std::thread::spawn(|| loop {
                    println!("still here");
                    std::thread::sleep(Duration::from_millis(5));
                });
                let _ = std::io::stdin().read_to_end(&mut vec![]);
                std::fs::write(folder.join("owned_ended"), "").unwrap();
            },
            // gives it to the new server and exits
            "old" => {
                let (requester, receiver) = requester();
                let (program, args, env) = this_test("owned");
                owned.start(runtime, program, args, env, folder.clone(), requester);
                assert_eq!(result(&receiver).0, Some(0));
                let (program, args, env) = this_test("new");
                let mut new = std::process::Command::new(program)
                    .args(args)
                    .envs(env)
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let given = give(new.as_raw_handle() as u64);
                assert_eq!(given.len(), 1);
                let mut stdin = new.stdin.take().unwrap();
                writeln!(stdin, "{}", serde_json::to_string(&given).unwrap()).unwrap();
                // (both read its output for a moment)
                std::thread::sleep(Duration::from_millis(300));
                std::process::exit(0);
            },
            "new" => {
                let mut given = String::new();
                std::io::stdin().lock().read_line(&mut given).unwrap();
                receive(serde_json::from_str(&given).unwrap());
                owned.adopt(runtime);
                std::thread::sleep(Duration::from_millis(1500));
                let goes_on = !owned.running[0].0.is_closed();
                let ended_before = folder.join("owned_ended").exists();
                let started = std::time::Instant::now();
                owned.end_all(runtime);
                let outcome = format!(
                    "goes on: {}, ended before: {}, ended in time: {}",
                    goes_on,
                    ended_before,
                    started.elapsed() < END_TIMEOUT
                );
                std::fs::write(folder.join("outcome.part"), outcome).unwrap();
                std::fs::rename(folder.join("outcome.part"), folder.join("outcome")).unwrap();
            },
            role => panic!("no such role: {}", role),
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_owned_process_outlives_the_server_that_hands_it_over() {
        let folder = tempfile::tempdir().unwrap();
        let old = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "owned_processes::tests::role_in_a_handover"])
            .args(["--nocapture", "--test-threads=1"])
            .env("ZELLIJ_TEST_HANDOVER_ROLE", "old")
            .env("ZELLIJ_TEST_HANDOVER_FOLDER", folder.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(old.success());
        let started = std::time::Instant::now();
        while !folder.path().join("outcome").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the new server failed"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            std::fs::read_to_string(folder.path().join("outcome")).unwrap(),
            "goes on: true, ended before: false, ended in time: true"
        );
        assert!(folder.path().join("owned_ended").exists());
    }

    #[test]
    fn an_owned_process_that_does_not_end_is_killed() {
        let _turn = wait_for_turn();
        let runtime = crate::global_async_runtime::get_tokio_runtime();
        let mut owned = OwnedProcesses::default();
        let (requester, receiver) = requester();
        let (program, args) = never_ends();
        owned.start(
            runtime,
            program,
            args,
            BTreeMap::new(),
            std::env::temp_dir(),
            requester,
        );
        assert_eq!(result(&receiver), (Some(0), "ready".to_owned()));
        let started = std::time::Instant::now();
        owned.end_all(runtime);
        let waited = started.elapsed();
        assert!(waited >= END_TIMEOUT && waited < END_TIMEOUT * 2);
    }

    #[test]
    fn an_owned_process_that_exits_first_reports_what_it_came_to() {
        let _turn = wait_for_turn();
        let runtime = crate::global_async_runtime::get_tokio_runtime();
        let mut owned = OwnedProcesses::default();
        let (requester, receiver) = requester();
        #[cfg(windows)]
        let (program, args): (PathBuf, Vec<String>) =
            ("cmd".into(), vec!["/C".into(), "exit 3".into()]);
        #[cfg(not(windows))]
        let (program, args): (PathBuf, Vec<String>) =
            ("sh".into(), vec!["-c".into(), "exit 3".into()]);
        owned.start(
            runtime,
            program,
            args,
            BTreeMap::new(),
            std::env::temp_dir(),
            requester,
        );
        assert_eq!(result(&receiver), (Some(3), String::new()));
        owned.end_all(runtime);
    }
}
