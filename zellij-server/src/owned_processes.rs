//! Processes that a session owns: those a plugin runs (`run_command`) with
//! `OWNED_BY_SESSION_CONTEXT_KEY` in the context, eg. the Zellij Remote bridge. They run for as
//! long as the session does, rather than until they are done:
//!
//! - the plugin gets the first line the process prints as its result (with exit code 0), or what
//!   it came to, if it exits before printing one;
//! - its stdin is kept open, and closed when the session ends - which tells it to end. It then
//!   has `END_TIMEOUT` to exit, or to print `detached` to go on by itself, before it is killed.
//!   (Its stdin closes too when the server is gone without ending the session, eg. it crashed.)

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
        runtime.spawn(async move {
            own(child, program, requester, end_receive).await;
            let _ = done_send.send(());
        });
        self.running.push((end_send, done_receive));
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

    #[test]
    fn an_owned_process_that_does_not_end_is_killed() {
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
