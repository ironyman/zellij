//! The bridge's configuration and its paired devices, kept next to the command palette's files
//! (in `<palette cache folder>/remote/`), where the palette can see whether it is set up.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

use crate::crypto::Identity;
use crate::wire::{decode_key, encode};

pub const DIR: &str = "remote";
pub const CONFIG_FILE: &str = "bridge.json";
const DEVICES_FILE: &str = "devices.json";
/// Written by the running bridge: its process id (one bridge at a time) and how each device is
/// connected, for `status` and the palette.
pub const STATUS_FILE: &str = "status.json";
pub const LOG_FILE: &str = "bridge.log";
/// The signaling server `setup` registers with, unless told another (`--server`,
/// `ZELLIJ_REMOTE_SERVER`); once registered, the bridge uses the one in `bridge.json`.
pub const DEFAULT_SERVER: &str = "https://34.27.220.175:8443";

/// What notifications pushed through the server (FCM, Pebble timeline) say - the only things that
/// are not end-to-end encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PushContent {
    /// The title and the task's prompt or session's name.
    #[default]
    Full,
    /// Only what happened ("AI task done"), nothing about the task.
    Generic,
    /// No pushes: devices learn about it when they connect.
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub server: String,
    /// The host token the server gave when registering (`h.<id>.<secret>`).
    pub token: String,
    pub host_id: String,
    pub name: String,
    /// The bridge's secret key (base64): devices know its public key from pairing.
    pub secret: String,
    #[serde(default = "yes")]
    pub allow_pane_input: bool,
    #[serde(default = "yes")]
    pub allow_task_changes: bool,
    #[serde(default = "yes")]
    pub notify_sessions: bool,
    #[serde(default)]
    pub push_content: PushContent,
    /// Whether the palette starts the bridge when Zellij starts.
    #[serde(default)]
    pub autostart: bool,
    /// Whether the bridge keeps running once the session that started it exits (it serves all
    /// the sessions either way).
    #[serde(default)]
    pub keep_running: bool,
    /// Whether devices may forward ports of this computer (eg. a web server on `localhost:3000`,
    /// to open on the phone): see `forward`.
    #[serde(default = "yes")]
    pub allow_forwarding: bool,
    /// Whether forwarded ports may be on other machines this one reaches, not only on itself.
    #[serde(default)]
    pub forward_any_host: bool,
    /// Whether devices may open the images, videos and text files a pane shows (see `files`).
    #[serde(default = "yes")]
    pub allow_files: bool,
}

fn yes() -> bool {
    true
}

impl Config {
    pub fn new(server: String, token: String, host_id: String, name: String) -> Self {
        Config {
            server,
            token,
            host_id,
            name,
            secret: encode(&Identity::generate().secret_bytes()),
            allow_pane_input: true,
            allow_task_changes: true,
            notify_sessions: true,
            push_content: PushContent::Full,
            autostart: false,
            keep_running: false,
            allow_forwarding: true,
            allow_files: true,
            forward_any_host: false,
        }
    }

    pub fn identity(&self) -> Result<Identity> {
        Ok(Identity::from_secret(decode_key(&self.secret)?))
    }
}

/// Where the files are (the palette's cache folder).
#[derive(Debug, Clone)]
pub struct Files {
    pub cache_dir: PathBuf,
}

impl Files {
    pub fn dir(&self) -> PathBuf {
        self.cache_dir.join(DIR)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir().join(name)
    }

    pub fn load_config(&self) -> Result<Config> {
        let path = self.path(CONFIG_FILE);
        let text = fs::read_to_string(&path)
            .map_err(|_| anyhow!("Zellij Remote is not set up (run \"Zellij Remote: Set up\" in the command palette)"))?;
        serde_json::from_str(&text).with_context(|| format!("{} has an error", path.display()))
    }

    pub fn save_config(&self, config: &Config) -> Result<()> {
        write_private(
            &self.path(CONFIG_FILE),
            &serde_json::to_string_pretty(config)?,
        )
    }

    pub fn load_devices(&self) -> Vec<PairedDevice> {
        fs::read_to_string(self.path(DEVICES_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<DeviceList>(&text).ok())
            .map(|list| list.devices)
            .unwrap_or_default()
    }

    pub fn save_devices(&self, devices: &[PairedDevice]) -> Result<()> {
        let list = DeviceList {
            devices: devices.to_vec(),
        };
        write_private(
            &self.path(DEVICES_FILE),
            &serde_json::to_string_pretty(&list)?,
        )
    }

    pub fn add_device(&self, device: PairedDevice) -> Result<()> {
        let mut devices = self.load_devices();
        devices.retain(|d| d.id != device.id);
        devices.push(device);
        self.save_devices(&devices)
    }

    pub fn remove_device(&self, id: &str) -> Result<bool> {
        let mut devices = self.load_devices();
        let before = devices.len();
        devices.retain(|d| d.id != id);
        self.save_devices(&devices)?;
        Ok(devices.len() != before)
    }
}

/// A device paired with this bridge, and its public key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub platform: String,
    /// Its public key (base64).
    pub public: String,
    pub paired: u64,
}

#[derive(Serialize, Deserialize)]
struct DeviceList {
    devices: Vec<PairedDevice>,
}

/// Writes a file only the user can read (where that can be asked for), in one go.
pub fn write_private(path: &Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, contents.to_owned() + "\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_devices_round_trip() {
        let dir = std::env::temp_dir().join(format!("zellij-remote-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let files = Files {
            cache_dir: dir.clone(),
        };
        assert!(files.load_config().is_err());
        let config = Config::new("http://x".into(), "h.a.b".into(), "a".into(), "desk".into());
        files.save_config(&config).unwrap();
        let loaded = files.load_config().unwrap();
        assert_eq!(
            loaded.identity().unwrap().public_bytes(),
            config.identity().unwrap().public_bytes()
        );
        assert_eq!(loaded.push_content, PushContent::Full);
        files
            .add_device(PairedDevice {
                id: "d1".into(),
                name: "Pixel".into(),
                platform: "android".into(),
                public: encode(&[1u8; 32]),
                paired: 1,
            })
            .unwrap();
        assert_eq!(files.load_devices().len(), 1);
        assert!(files.remove_device("d1").unwrap());
        assert!(!files.remove_device("d1").unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_options_have_defaults() {
        let config: Config = serde_json::from_str(
            r#"{"server":"http://x","token":"h.a.b","host_id":"a","name":"n","secret":"AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="}"#,
        )
        .unwrap();
        assert!(config.allow_pane_input && config.notify_sessions);
        assert!(!config.autostart && !config.keep_running);
        assert!(config.allow_forwarding && !config.forward_any_host);
        assert!(config.allow_files);
        assert_eq!(config.push_content, PushContent::Full);
    }
}
