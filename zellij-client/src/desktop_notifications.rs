//! The desktop notifications the server asks this client to show about its panes (see
//! `ServerToClientMsg::DesktopNotification`). Clicking one brings the terminal Zellij runs in to
//! the front and goes to the pane. The client shows them, and not the server, as it knows its
//! terminal's window. On Windows only: elsewhere there is no way to tell which window that is.

use crate::os_input_output::ClientOsApi;
use zellij_utils::ipc::DesktopNotificationContent;

#[cfg(windows)]
#[path = "./desktop_notifications_windows.rs"]
mod windows_toasts;

#[derive(Default)]
pub(crate) struct DesktopNotifications {
    #[cfg(windows)]
    toasts: Option<windows_toasts::Toasts>,
}

impl DesktopNotifications {
    /// Shows `content` for the pane, in place of what was shown for it (None: takes that away).
    #[cfg(windows)]
    pub fn update(
        &mut self,
        os_input: &dyn ClientOsApi,
        terminal_id: u32,
        content: Option<DesktopNotificationContent>,
    ) {
        if self.toasts.is_none() && content.is_none() {
            return;
        }
        self.toasts
            .get_or_insert_with(|| windows_toasts::Toasts::new(os_input.box_clone()))
            .update(terminal_id, content);
    }
    #[cfg(not(windows))]
    pub fn update(
        &mut self,
        _os_input: &dyn ClientOsApi,
        _terminal_id: u32,
        _content: Option<DesktopNotificationContent>,
    ) {
    }
}
