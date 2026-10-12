//! Desktop notifications (eg. when an AI task finished), shown with what the system has: a toast
//! through PowerShell on Windows, `notify-send` on Linux, `osascript` on macOS. Each is tried in
//! turn until one works (a `RunCommandResult` that should be passed to `handle_result`).

use std::collections::BTreeMap;

use zellij_tile::prelude::run_command;

const CONTEXT_KEY: &str = "command_palette_notify";
const TITLE_KEY: &str = "command_palette_notify_title";
const BODY_KEY: &str = "command_palette_notify_body";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Notifier {
    WindowsToast,
    NotifySend,
    Osascript,
}

impl Notifier {
    const ALL: [Notifier; 3] = [
        Notifier::WindowsToast,
        Notifier::NotifySend,
        Notifier::Osascript,
    ];
    fn name(self) -> &'static str {
        match self {
            Notifier::WindowsToast => "windows",
            Notifier::NotifySend => "notify-send",
            Notifier::Osascript => "osascript",
        }
    }
    fn command(self, title: &str, body: &str) -> Vec<String> {
        match self {
            Notifier::WindowsToast => vec![
                "powershell.exe".to_owned(),
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                windows_toast_script(title, body),
            ],
            Notifier::NotifySend => vec![
                "notify-send".to_owned(),
                "--app-name=Zellij".to_owned(),
                title.to_owned(),
                body.to_owned(),
            ],
            Notifier::Osascript => vec![
                "osascript".to_owned(),
                "-e".to_owned(),
                format!(
                    "display notification {} with title {}",
                    applescript_string(body),
                    applescript_string(title)
                ),
            ],
        }
    }
}

/// Shows a notification.
pub fn notify(title: &str, body: &str) {
    run(Notifier::WindowsToast, title, body);
}

fn run(notifier: Notifier, title: &str, body: &str) {
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), notifier.name().to_owned());
    context.insert(TITLE_KEY.to_owned(), title.to_owned());
    context.insert(BODY_KEY.to_owned(), body.to_owned());
    let command = notifier.command(title, body);
    let command: Vec<&str> = command.iter().map(|s| s.as_str()).collect();
    run_command(&command, context);
}

/// Returns whether this result belongs to a notification (trying the next way to show it if
/// this one did not work).
pub fn handle_result(exit_code: Option<i32>, context: &BTreeMap<String, String>) -> bool {
    let Some(name) = context.get(CONTEXT_KEY) else {
        return false;
    };
    if exit_code != Some(0) {
        let tried = Notifier::ALL.iter().position(|n| n.name() == name);
        if let Some(next) = tried.and_then(|index| Notifier::ALL.get(index + 1)) {
            let title = context.get(TITLE_KEY).cloned().unwrap_or_default();
            let body = context.get(BODY_KEY).cloned().unwrap_or_default();
            run(*next, &title, &body);
        }
    }
    true
}

/// A PowerShell script showing a toast (attributed to PowerShell, which is registered to show
/// them on every Windows install).
fn windows_toast_script(title: &str, body: &str) -> String {
    // in a single quoted PowerShell string, only the quote itself needs doubling
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    format!(
        "$ErrorActionPreference = 'Stop'; \
         [void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]; \
         $xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
         $texts = $xml.GetElementsByTagName('text'); \
         [void]$texts.Item(0).AppendChild($xml.CreateTextNode({})); \
         [void]$texts.Item(1).AppendChild($xml.CreateTextNode({})); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($xml))",
        quote(title),
        quote(body)
    )
}

fn applescript_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_quoted_for_each_notifier() {
        let script = windows_toast_script("AI task done", "fix Bob's bug");
        assert!(script.contains("CreateTextNode('fix Bob''s bug')"));
        assert!(script.contains("'{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell"));
        assert_eq!(
            Notifier::Osascript.command("t", "say \"hi\"")[2],
            "display notification \"say \\\"hi\\\"\" with title \"t\""
        );
    }
}
