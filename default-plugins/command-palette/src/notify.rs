//! Desktop notifications (eg. when an AI task finished), shown with what the system has: a toast
//! through PowerShell on Windows, `notify-send` on Linux, `osascript` on macOS. Each is tried in
//! turn until one works (a `RunCommandResult` that should be passed to `handle_result`).

use std::collections::BTreeMap;

use zellij_tile::prelude::run_command;

const CONTEXT_KEY: &str = "command_palette_notify";
const TITLE_KEY: &str = "command_palette_notify_title";
const BODY_KEY: &str = "command_palette_notify_body";
const DURATION_KEY: &str = "command_palette_notify_duration";

/// How long a notification stays on screen (the `notification_duration` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Duration {
    /// The system default (about 5 seconds on Windows).
    Short,
    /// About 25 seconds on Windows.
    Long,
    /// Until dismissed.
    Persistent,
}

impl Duration {
    fn from_option(value: Option<&str>) -> Self {
        match value {
            Some("short") => Duration::Short,
            Some("persistent") => Duration::Persistent,
            _ => Duration::Long,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Duration::Short => "short",
            Duration::Long => "long",
            Duration::Persistent => "persistent",
        }
    }
}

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
    fn command(self, title: &str, body: &str, duration: Duration) -> Vec<String> {
        match self {
            Notifier::WindowsToast => vec![
                "powershell.exe".to_owned(),
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                windows_toast_script(title, body, duration),
            ],
            Notifier::NotifySend => {
                let mut command = vec!["notify-send".to_owned(), "--app-name=Zellij".to_owned()];
                match duration {
                    Duration::Short => {},
                    // some notification daemons (eg. GNOME's) ignore the timeout
                    Duration::Long => command.push("--expire-timeout=25000".to_owned()),
                    Duration::Persistent => command.push("--urgency=critical".to_owned()),
                }
                command.push(title.to_owned());
                command.push(body.to_owned());
                command
            },
            // how long these stay is up to the notification style chosen in System Settings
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

/// Shows a notification, for as long as `duration` (the `notification_duration` option) says.
pub fn notify(title: &str, body: &str, duration: Option<&str>) {
    run(
        Notifier::WindowsToast,
        title,
        body,
        Duration::from_option(duration),
    );
}

fn run(notifier: Notifier, title: &str, body: &str, duration: Duration) {
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), notifier.name().to_owned());
    context.insert(TITLE_KEY.to_owned(), title.to_owned());
    context.insert(BODY_KEY.to_owned(), body.to_owned());
    context.insert(DURATION_KEY.to_owned(), duration.name().to_owned());
    let command = notifier.command(title, body, duration);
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
            let duration = Duration::from_option(context.get(DURATION_KEY).map(|d| d.as_str()));
            run(*next, &title, &body, duration);
        }
    }
    true
}

/// A PowerShell script showing a toast (attributed to PowerShell, which is registered to show
/// them on every Windows install).
fn windows_toast_script(title: &str, body: &str, duration: Duration) -> String {
    // in a single quoted PowerShell string, only the quote itself needs doubling
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let duration = match duration {
        Duration::Short => "",
        Duration::Long => "$xml.DocumentElement.SetAttribute('duration', 'long'); ",
        // a reminder stays until dismissed, but only when it has a button
        Duration::Persistent => {
            "$xml.DocumentElement.SetAttribute('scenario', 'reminder'); \
             $actions = $xml.CreateElement('actions'); \
             $action = $xml.CreateElement('action'); \
             $action.SetAttribute('activationType', 'system'); \
             $action.SetAttribute('arguments', 'dismiss'); \
             $action.SetAttribute('content', ''); \
             [void]$actions.AppendChild($action); \
             [void]$xml.DocumentElement.AppendChild($actions); "
        },
    };
    format!(
        "$ErrorActionPreference = 'Stop'; \
         [void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]; \
         $xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02); \
         $texts = $xml.GetElementsByTagName('text'); \
         [void]$texts.Item(0).AppendChild($xml.CreateTextNode({})); \
         [void]$texts.Item(1).AppendChild($xml.CreateTextNode({})); \
         {}\
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}}\\WindowsPowerShell\\v1.0\\powershell.exe').Show([Windows.UI.Notifications.ToastNotification]::new($xml))",
        quote(title),
        quote(body),
        duration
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
        let script = windows_toast_script("AI task done", "fix Bob's bug", Duration::Short);
        assert!(script.contains("CreateTextNode('fix Bob''s bug')"));
        assert!(script.contains("'{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell"));
        assert_eq!(
            Notifier::Osascript.command("t", "say \"hi\"", Duration::Long)[2],
            "display notification \"say \\\"hi\\\"\" with title \"t\""
        );
    }

    #[test]
    fn duration_defaults_to_long() {
        assert_eq!(Duration::from_option(None), Duration::Long);
        assert_eq!(Duration::from_option(Some("short")), Duration::Short);
        assert_eq!(
            Duration::from_option(Some("persistent")),
            Duration::Persistent
        );
        let script = |duration| windows_toast_script("t", "b", duration);
        assert!(!script(Duration::Short).contains("SetAttribute"));
        assert!(script(Duration::Long).contains("SetAttribute('duration', 'long')"));
        assert!(script(Duration::Persistent).contains("SetAttribute('scenario', 'reminder')"));
        let notify_send = Notifier::NotifySend.command("t", "b", Duration::Persistent);
        assert_eq!(notify_send[2], "--urgency=critical");
        assert_eq!(&notify_send[3..], ["t", "b"]);
    }
}
