//! The Zellij Remote app's native library: the `zellij-remote` device client (end-to-end
//! encryption, TCP hole punching, relay fallback) behind a small C ABI, which the app calls with
//! `dart:ffi` (see `lib/native.dart`). Everything goes in and out as JSON strings.
//!
//! - `zr_pair(request)` pairs (blocking): `{server, code, name, platform, push?}` ->
//!   `{ok: true, pairing}` or `{ok: false, error}`.
//! - `zr_connect(pairing)` starts a client and returns its handle (0 on error).
//! - `zr_send(handle, message)` sends a message to the bridge; `zr_retry_direct(handle)` tries the
//!   direct connection again; `zr_reconnect(handle)` starts over (a new connection to the server
//!   and a new session with the bridge).
//! - `zr_forwards(handle, forwards)` sets the forwarded ports: `[{local_port, host, port}]`
//!   (connections to `127.0.0.1:local_port` on the phone go to `host:port` on the bridge's
//!   computer); `forwards` events say how each is doing.
//! - `zr_poll(handle, timeout_ms)` returns the next event, or null when none came in time (a
//!   `{"t":"closed"}` event ends the client).
//! - `zr_close(handle)`; `zr_free(string)` frees every string this library returns.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use zellij_remote::device::{self, Command, DevicePairing};
use zellij_remote::forward::Forward;

struct Slot {
    commands: mpsc::UnboundedSender<Command>,
    events: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>>,
}

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a tokio runtime")
    })
}

fn clients() -> &'static Mutex<HashMap<u64, Slot>> {
    static CLIENTS: OnceLock<Mutex<HashMap<u64, Slot>>> = OnceLock::new();
    CLIENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn read(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: the app passes NUL terminated UTF-8 strings it owns for the duration of the call
    unsafe { CStr::from_ptr(text) }.to_str().ok().map(str::to_owned)
}

fn give(value: Value) -> *mut c_char {
    CString::new(value.to_string())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// Pairs with the bridge showing the code. Blocking: call it off the UI thread.
#[no_mangle]
pub extern "C" fn zr_pair(request: *const c_char) -> *mut c_char {
    let outcome = catch_unwind(|| -> Result<Value, String> {
        let request: Value = serde_json::from_str(&read(request).ok_or("no request")?).map_err(|e| e.to_string())?;
        let field = |key: &str| request[key].as_str().unwrap_or("").to_owned();
        let push = request.get("push").filter(|push| !push.is_null()).cloned();
        let pairing = device::pair(&field("server"), &field("code"), &field("name"), &field("platform"), push)
            .map_err(|e| format!("{:#}", e))?;
        Ok(json!({"ok": true, "pairing": pairing}))
    });
    give(match outcome {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => json!({"ok": false, "error": error}),
        Err(_) => json!({"ok": false, "error": "internal error"}),
    })
}

#[no_mangle]
pub extern "C" fn zr_connect(pairing: *const c_char) -> u64 {
    catch_unwind(|| {
        let Some(pairing) = read(pairing).and_then(|text| serde_json::from_str::<DevicePairing>(&text).ok()) else {
            return 0;
        };
        let _guard = runtime().enter();
        let Ok(client) = device::start(pairing) else {
            return 0;
        };
        let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        clients().lock().expect("not poisoned").insert(
            handle,
            Slot {
                commands: client.commands,
                events: Arc::new(tokio::sync::Mutex::new(client.events)),
            },
        );
        handle
    })
    .unwrap_or(0)
}

fn command(handle: u64, command: Command) -> i32 {
    let clients = clients().lock().expect("not poisoned");
    match clients.get(&handle) {
        Some(slot) if slot.commands.send(command).is_ok() => 0,
        _ => -1,
    }
}

#[no_mangle]
pub extern "C" fn zr_send(handle: u64, message: *const c_char) -> i32 {
    match read(message).and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
        Some(message) => command(handle, Command::Send(message)),
        None => -2,
    }
}

#[no_mangle]
pub extern "C" fn zr_retry_direct(handle: u64) -> i32 {
    command(handle, Command::RetryDirect)
}

#[no_mangle]
pub extern "C" fn zr_reconnect(handle: u64) -> i32 {
    command(handle, Command::Reconnect)
}

#[no_mangle]
pub extern "C" fn zr_forwards(handle: u64, forwards: *const c_char) -> i32 {
    match read(forwards).and_then(|text| serde_json::from_str::<Vec<Forward>>(&text).ok()) {
        Some(forwards) => command(handle, Command::Forwards(forwards)),
        None => -2,
    }
}

/// The next event, or null if none came within `timeout_ms`. Blocking: call it from a background
/// isolate.
#[no_mangle]
pub extern "C" fn zr_poll(handle: u64, timeout_ms: u32) -> *mut c_char {
    let events = {
        let clients = clients().lock().expect("not poisoned");
        match clients.get(&handle) {
            Some(slot) => slot.events.clone(),
            None => return give(json!({"t": "closed"})),
        }
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        runtime().block_on(async {
            let mut events = events.lock().await;
            tokio::time::timeout(Duration::from_millis(timeout_ms as u64), events.recv()).await
        })
    }));
    match outcome {
        Ok(Ok(Some(event))) => give(event),
        Ok(Ok(None)) | Err(_) => give(json!({"t": "closed"})),
        Ok(Err(_)) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn zr_close(handle: u64) {
    if let Some(slot) = clients().lock().expect("not poisoned").remove(&handle) {
        let _ = slot.commands.send(Command::Stop);
    }
}

#[no_mangle]
pub extern "C" fn zr_free(text: *mut c_char) {
    if !text.is_null() {
        // SAFETY: only strings from `give` reach here, once
        drop(unsafe { CString::from_raw(text) });
    }
}
