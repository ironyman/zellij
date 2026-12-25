//! Windows toasts for `desktop_notifications`, and finding and raising the terminal's window (and
//! its tab, in Windows Terminal) when one is clicked.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{IInspectable, Interface, Ref, Result, BSTR, HSTRING};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationSelectionItemPattern, TreeScope_Descendants,
    UIA_ControlTypePropertyId, UIA_SelectionItemPatternId, UIA_TabItemControlTypeId,
};
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier};
use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::System::Console::{GetConsoleTitleW, GetConsoleWindow, SetConsoleTitleW};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, VK_MENU};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow,
    GA_ROOTOWNER, GW_OWNER, SW_RESTORE,
};
use zellij_utils::input::actions::Action;
use zellij_utils::ipc::{ClientToServerMsg, DesktopNotificationContent};

use crate::os_input_output::ClientOsApi;

const WINDOWS_TERMINAL_CLASS: &str = "CASCADIA_HOSTING_WINDOW_CLASS";
const PSEUDO_CONSOLE_CLASS: &str = "PseudoConsoleWindow";
/// How long to look for our tab in Windows Terminal.
const FIND_TAB_TIMEOUT: Duration = Duration::from_millis(1500);

enum Job {
    Update(u32, Option<DesktopNotificationContent>),
    Clicked(u32),
    Quit,
}

/// Shows toasts from a thread of its own. Dropping it takes them away: nothing would answer a
/// click on them anymore.
pub struct Toasts {
    jobs: Sender<Job>,
    thread: Option<JoinHandle<()>>,
}

impl Toasts {
    pub fn new(os_input: Box<dyn ClientOsApi>) -> Self {
        let (jobs, received) = channel();
        let clicks = jobs.clone();
        let thread = std::thread::Builder::new()
            .name("desktop_notifications".to_owned())
            .spawn(move || {
                let mut shown = match Shown::open(clicks) {
                    Ok(shown) => shown,
                    Err(e) => {
                        log::error!("Desktop notifications are off: {}", e);
                        return;
                    },
                };
                for job in received {
                    match job {
                        Job::Update(terminal_id, Some(content)) => {
                            if let Err(e) = shown.show(terminal_id, &content) {
                                log::error!("Could not show a desktop notification: {}", e);
                            }
                        },
                        Job::Update(terminal_id, None) => shown.withdraw(terminal_id),
                        Job::Clicked(terminal_id) => {
                            shown.toasts.remove(&terminal_id);
                            os_input.send_to_server(ClientToServerMsg::Action {
                                action: Action::FocusTerminalPaneWithId {
                                    pane_id: terminal_id,
                                    should_float_if_hidden: true,
                                    should_be_in_place_if_hidden: false,
                                },
                                terminal_id: None,
                                client_id: None,
                                is_cli_client: false,
                            });
                            raise_terminal();
                        },
                        Job::Quit => break,
                    }
                }
                shown.withdraw_all();
            })
            .map_err(|e| log::error!("Desktop notifications are off: {}", e))
            .ok();
        Toasts { jobs, thread }
    }
    pub fn update(&self, terminal_id: u32, content: Option<DesktopNotificationContent>) {
        let _ = self.jobs.send(Job::Update(terminal_id, content));
    }
}

impl Drop for Toasts {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Shown {
    notifier: ToastNotifier,
    app_id: HSTRING,
    /// So that other clients' toasts are left alone
    group: HSTRING,
    /// By terminal id. Kept, as their click handlers go away with them.
    toasts: HashMap<u32, ToastNotification>,
    jobs: Sender<Job>,
}

impl Shown {
    fn open(jobs: Sender<Job>) -> Result<Self> {
        // (an error means this thread was set up already)
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        if let Err(e) = zellij_utils::desktop_integration::platform::register_app() {
            log::error!(
                "Could not register Zellij for desktop notifications: {:#}",
                e
            );
        }
        let app_id = HSTRING::from(zellij_utils::desktop_integration::windows_app_id());
        Ok(Shown {
            notifier: ToastNotificationManager::CreateToastNotifierWithId(&app_id)?,
            app_id,
            group: HSTRING::from(format!("client-{}", std::process::id())),
            toasts: HashMap::new(),
            jobs,
        })
    }
    fn show(&mut self, terminal_id: u32, content: &DesktopNotificationContent) -> Result<()> {
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(
            "<toast><visual><binding template=\"ToastGeneric\"><text/><text/></binding></visual></toast>",
        ))?;
        let texts = document.GetElementsByTagName(&HSTRING::from("text"))?;
        for (index, text) in [&content.title, &content.body].into_iter().enumerate() {
            let text = document.CreateTextNode(&HSTRING::from(printable(text)))?;
            texts.Item(index as u32)?.AppendChild(&text)?;
        }
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.SetTag(&HSTRING::from(terminal_id.to_string()))?;
        toast.SetGroup(&self.group)?;
        let jobs = self.jobs.clone();
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_: Ref<ToastNotification>, _: Ref<IInspectable>| {
                let _ = jobs.send(Job::Clicked(terminal_id));
                Ok(())
            },
        ))?;
        self.notifier.Show(&toast)?;
        self.toasts.insert(terminal_id, toast);
        Ok(())
    }
    fn withdraw(&mut self, terminal_id: u32) {
        if self.toasts.remove(&terminal_id).is_some() {
            let tag = HSTRING::from(terminal_id.to_string());
            let removed = ToastNotificationManager::History().and_then(|history| {
                history.RemoveGroupedTagWithId(&tag, &self.group, &self.app_id)
            });
            if let Err(e) = removed {
                log::info!("Could not withdraw a desktop notification: {}", e);
            }
        }
    }
    fn withdraw_all(&mut self) {
        if !self.toasts.is_empty() {
            let _ = ToastNotificationManager::History()
                .and_then(|history| history.RemoveGroupWithId(&self.group, &self.app_id));
        }
    }
}

/// Without the control characters XML does not allow.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// Brings the terminal this client runs in to the front, at our tab.
fn raise_terminal() {
    let Some(window) = terminal_window() else {
        log::info!("Could not find the window of the terminal Zellij runs in");
        return;
    };
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
        if GetForegroundWindow() != window {
            // (Windows lets only the program that got the last input do that: a press of Alt,
            // which does nothing by itself, makes it us)
            keybd_event(VK_MENU as u8, 0, 0, 0);
            SetForegroundWindow(window);
            keybd_event(VK_MENU as u8, 0, KEYEVENTF_KEYUP, 0);
        }
    }
    if window_class(window) == WINDOWS_TERMINAL_CLASS {
        if let Err(e) = select_windows_terminal_tab(window) {
            log::info!(
                "Could not switch to Zellij's tab in Windows Terminal: {}",
                e
            );
        }
    }
}

/// The window of the terminal: the console's own (conhost), the one that Windows Terminal says
/// owns the console, or else that of the closest program we were started from that has one.
fn terminal_window() -> Option<HWND> {
    unsafe {
        let console = GetConsoleWindow();
        if !console.is_null() {
            let owner = GetAncestor(console, GA_ROOTOWNER);
            if !owner.is_null()
                && IsWindowVisible(owner) != 0
                && window_class(owner) != PSEUDO_CONSOLE_CLASS
            {
                return Some(owner);
            }
        }
    }
    let windows = main_windows();
    ancestors(std::process::id(), &parent_pids())
        .into_iter()
        .find_map(|pid| windows.get(&pid).copied())
}

fn window_class(window: HWND) -> String {
    let mut name = [0u16; 256];
    let length = unsafe { GetClassNameW(window, name.as_mut_ptr(), name.len() as i32) };
    String::from_utf16_lossy(&name[..length.max(0) as usize])
}

/// The front main window of each process that has one.
fn main_windows() -> HashMap<u32, HWND> {
    unsafe extern "system" fn add(window: HWND, windows: LPARAM) -> i32 {
        let windows = &mut *(windows as *mut HashMap<u32, HWND>);
        if IsWindowVisible(window) != 0
            && GetWindow(window, GW_OWNER).is_null()
            && GetWindowTextLengthW(window) > 0
        {
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            windows.entry(pid).or_insert(window);
        }
        1
    }
    let mut windows: HashMap<u32, HWND> = HashMap::new();
    unsafe { EnumWindows(Some(add), &mut windows as *mut _ as LPARAM) };
    // (the desktop itself is a window of Explorer: a terminal started from the Start menu whose
    // window was not found must not bring up a folder)
    let explorer = unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(
            windows_sys::Win32::UI::WindowsAndMessaging::GetShellWindow(),
            &mut pid,
        );
        pid
    };
    windows.remove(&explorer);
    windows
}

fn parent_pids() -> HashMap<u32, u32> {
    let mut parents = HashMap::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return parents;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = Process32FirstW(snapshot, &mut entry);
        while found != 0 {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            found = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    parents
}

/// The processes `pid` was started from, closest first.
fn ancestors(pid: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
    let mut chain = vec![];
    let mut current = pid;
    // (pids are reused, so the chain can loop)
    while let Some(parent) = parents.get(&current).copied() {
        if parent == 0 || parent == pid || chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        current = parent;
    }
    chain
}

/// Windows Terminal has no way to ask for the tab of a console, but its tabs are named after
/// their consoles' titles: ours gets a title of its own for a moment, and the tab that shows it is
/// selected through UI Automation, as a screen reader would.
fn select_windows_terminal_tab(window: HWND) -> Result<()> {
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
    let element = unsafe {
        automation.ElementFromHandle(windows::Win32::Foundation::HWND(window as *mut _))?
    };
    let is_tab = unsafe {
        automation.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TabItemControlTypeId.0),
        )?
    };
    let marker = format!("Zellij {}", uuid::Uuid::new_v4());
    let title = console_title();
    let result = (|| {
        let started = Instant::now();
        while started.elapsed() < FIND_TAB_TIMEOUT {
            // (again each time: Zellij may set its own title meanwhile)
            if console_title() != marker {
                set_console_title(&marker);
            }
            std::thread::sleep(Duration::from_millis(30));
            let tabs = unsafe { element.FindAll(TreeScope_Descendants, &is_tab)? };
            for index in 0..unsafe { tabs.Length()? } {
                let tab = unsafe { tabs.GetElement(index)? };
                let name: BSTR = unsafe { tab.CurrentName()? };
                if name.to_string().contains(&marker) {
                    let pattern = unsafe { tab.GetCurrentPattern(UIA_SelectionItemPatternId)? };
                    let item: IUIAutomationSelectionItemPattern = pattern.cast()?;
                    return unsafe { item.Select() };
                }
            }
        }
        log::info!("No tab of Windows Terminal shows Zellij's title");
        Ok(())
    })();
    if console_title() == marker {
        set_console_title(&title);
    }
    result
}

fn console_title() -> String {
    let mut title = vec![0u16; 4096];
    let length = unsafe { GetConsoleTitleW(title.as_mut_ptr(), title.len() as u32) };
    String::from_utf16_lossy(&title[..(length as usize).min(title.len())])
}

fn set_console_title(title: &str) {
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { SetConsoleTitleW(title.as_ptr()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_programs_zellij_was_started_from_are_found_closest_first() {
        let parents = HashMap::from([(5, 4), (4, 3), (3, 0), (9, 5)]);
        assert_eq!(ancestors(5, &parents), vec![4, 3]);
        // (a reused pid)
        let looping = HashMap::from([(5, 4), (4, 3), (3, 4)]);
        assert_eq!(ancestors(5, &looping), vec![4, 3]);
    }
}
