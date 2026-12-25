//! The actions of the AI agents' notification rules (see `zellij_utils::agent_notifications`)
//! that happen outside the screen: sounds, speaking, a rule's command, Zellij's notice and the
//! desktop notifications. They run on other threads, so the screen never waits for them.

use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use zellij_utils::agent_notifications::Sound;
use zellij_utils::ipc::{DesktopNotificationContent, ServerToClientMsg};

use crate::os_input_output::ServerOsApi;
use crate::ClientId;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn hidden(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

fn in_background(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
    {
        log::error!("Could not start {}: {}", name, e);
    }
}

/// Runs `command` and waits for it (on a background thread), logging a failure to start it.
fn run_and_wait(mut command: Command, what: &str) -> bool {
    match hidden(&mut command).spawn() {
        Ok(mut child) => {
            let _ = child.wait();
            true
        },
        Err(e) => {
            log::info!("Could not run {}: {}", what, e);
            false
        },
    }
}

/// Plays `sound` at `volume` (0 to 100).
pub fn play(sound: Sound, volume: u8) {
    in_background("notification_sound", move || {
        let wav = zellij_utils::agent_notifications::wav(sound, volume);
        play_wav(wav, sound);
    });
}

#[cfg(windows)]
fn play_wav(wav: Vec<u8>, _sound: Sound) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
    // (played from memory, so no file; synchronously, as the buffer has to outlive it)
    let played = unsafe {
        PlaySoundW(
            wav.as_ptr() as _,
            0 as _,
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        )
    };
    if played == 0 {
        log::info!("Could not play a notification sound");
    }
}

#[cfg(not(windows))]
fn play_wav(wav: Vec<u8>, sound: Sound) {
    let folder = zellij_utils::consts::ZELLIJ_CACHE_DIR.join("sounds");
    let path = folder.join(format!("{}.wav", sound.as_str()));
    // (written each time: the volume may have changed)
    if std::fs::create_dir_all(&folder)
        .and_then(|_| std::fs::write(&path, &wav))
        .is_err()
    {
        log::info!("Could not write the sound {}", path.display());
        return;
    }
    let players: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("afplay", &[])]
    } else {
        &[("paplay", &[]), ("pw-play", &[]), ("aplay", &["-q"])]
    };
    for (program, args) in players {
        let mut command = Command::new(program);
        command.args(*args).arg(&path);
        if run_and_wait(command, program) {
            return;
        }
    }
}

/// Says `text` aloud.
pub fn speak(text: String) {
    in_background("notification_speech", move || {
        #[cfg(windows)]
        {
            // (the text from the environment, so nothing in it is read as PowerShell)
            let mut command = Command::new("powershell.exe");
            command
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "Add-Type -AssemblyName System.Speech; \
                     (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak($env:ZELLIJ_SPEAK_TEXT)",
                ])
                .env("ZELLIJ_SPEAK_TEXT", &text);
            run_and_wait(command, "powershell (speech)");
        }
        #[cfg(target_os = "macos")]
        {
            let mut command = Command::new("say");
            command.arg("--").arg(&text);
            run_and_wait(command, "say");
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            for program in ["spd-say", "espeak-ng", "espeak"] {
                let mut command = Command::new(program);
                if program == "spd-say" {
                    command.arg("--wait");
                }
                command.arg("--").arg(&text);
                if run_and_wait(command, program) {
                    break;
                }
            }
        }
    });
}

/// Runs a rule's `command` in a shell, with `env` (who and what it is about) and in `cwd`.
pub fn run_command(command: String, env: Vec<(String, String)>, cwd: Option<std::path::PathBuf>) {
    in_background("notification_command", move || {
        let mut shell = if cfg!(windows) {
            let mut shell = Command::new("cmd.exe");
            shell.arg("/C").arg(&command);
            shell
        } else {
            let mut shell = Command::new("sh");
            shell.arg("-c").arg(&command);
            shell
        };
        shell.envs(env);
        if let Some(cwd) = cwd.filter(|cwd| cwd.is_dir()) {
            shell.current_dir(cwd);
        }
        run_and_wait(shell, &command);
    });
}

/// Has the clients in ordinary terminals show desktop notifications: the client knows its
/// terminal's window, which a click brings to the front. While the Zellij app runs it shows them
/// itself, for all sessions.
#[derive(Debug)]
pub struct DesktopNotifier {
    jobs: Sender<(ClientId, u32, Option<DesktopNotificationContent>)>,
}

impl DesktopNotifier {
    pub fn new(os_input: Box<dyn ServerOsApi>) -> Self {
        Self::with_app_check(os_input, zellij_utils::app_control::app_is_running)
    }
    // (one thread, so that a notification and its withdrawal stay in order; asking the app can
    // take a moment)
    fn with_app_check(
        os_input: Box<dyn ServerOsApi>,
        app_is_running: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        let (jobs, received) = channel::<(ClientId, u32, Option<DesktopNotificationContent>)>();
        in_background("desktop_notifier", move || {
            for (client_id, terminal_id, content) in received {
                if content.is_some() && app_is_running() {
                    continue;
                }
                let _ = os_input.send_to_client(
                    client_id,
                    ServerToClientMsg::DesktopNotification {
                        terminal_id,
                        content,
                    },
                );
            }
        });
        DesktopNotifier { jobs }
    }
    /// Shows `content` for the pane, in place of what was shown for it (None: takes that away).
    pub fn send(
        &self,
        client_id: ClientId,
        terminal_id: u32,
        content: Option<DesktopNotificationContent>,
    ) {
        let _ = self.jobs.send((client_id, terminal_id, content));
    }
}

/// Shows Zellij's notice for the pane `pane_id` of `session` (as `zellij prompt notify` does):
/// it names the pane, and its tab when someone is in another one.
pub fn notice(session: String, pane_id: u32, message: String) {
    in_background("notification_notice", move || {
        let Ok(program) = std::env::current_exe() else {
            return;
        };
        let mut command = Command::new(program);
        command
            .args(["prompt", "notify", "--timeout", "8s", "--"])
            .arg(&message)
            .env("ZELLIJ", "0")
            .env("ZELLIJ_SESSION_NAME", &session)
            .env("ZELLIJ_PANE_ID", pane_id.to_string());
        run_and_wait(command, "zellij prompt notify");
    });
}
