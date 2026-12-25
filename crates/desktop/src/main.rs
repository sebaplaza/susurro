//! Desktop app: the shared Svelte UI talks to the core through Tauri commands, and every core
//! `Update` reaches the UI as the `update` event.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use susurro_core::audio::{self, Audio, AudioSettings, Devices};
use susurro_core::{Command, Config, Session};
use tauri::menu::{MenuBuilder, MenuItem, MenuItemBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};

struct Live {
    session: Session,
    audio: Audio,
}

#[derive(Default)]
struct AppState(Mutex<Option<Live>>);

impl AppState {
    fn lock(&self) -> MutexGuard<'_, Option<Live>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[tauri::command]
async fn connect(
    app: AppHandle,
    state: State<'_, AppState>,
    config: Config,
    audio: AudioSettings,
) -> Result<(), String> {
    if let Some(old) = state.lock().take() {
        let _ = old.session.apply(Command::Disconnect);
    }
    let connected = susurro_core::connect(config).await.map_err(|e| e.to_string())?;
    let audio = match Audio::start(connected.session.clone(), connected.voice, &audio) {
        Ok(audio) => audio,
        Err(err) => {
            let _ = connected.session.apply(Command::Disconnect);
            return Err(format!("audio: {err}"));
        }
    };
    let mut updates = connected.updates;
    tauri::async_runtime::spawn(async move {
        while let Some(update) = updates.recv().await {
            let _ = app.emit("update", update);
        }
    });
    *state.lock() = Some(Live { session: connected.session, audio });
    Ok(())
}

#[tauri::command]
fn send(state: State<'_, AppState>, command: Command) -> Result<(), String> {
    let live = state.lock();
    let live = live.as_ref().ok_or("not connected")?;
    live.session.apply(command).map_err(|e| e.to_string())
}

#[tauri::command]
fn talk(state: State<'_, AppState>, on: bool) {
    if let Some(live) = state.lock().as_ref() {
        live.audio.set_talking(on);
    }
}

#[tauri::command]
fn test_mic(state: State<'_, AppState>, on: bool) {
    if let Some(live) = state.lock().as_ref() {
        live.audio.set_testing(on);
    }
}

#[tauri::command]
fn mic_level(state: State<'_, AppState>) -> f32 {
    state.lock().as_ref().map_or(0.0, |live| live.audio.mic_level())
}

#[tauri::command]
fn voice_detected(state: State<'_, AppState>) -> bool {
    state.lock().as_ref().is_some_and(|live| live.audio.voice_detected())
}

/// A Mumble server that announces itself on the local network.
#[derive(Serialize)]
struct LanServer {
    /// Name the server announces (untrusted text).
    name: String,
    host: String,
    port: u16,
}

#[tauri::command]
async fn discover_servers() -> Result<Vec<LanServer>, String> {
    tauri::async_runtime::spawn_blocking(|| browse_lan(Duration::from_secs(2))).await.map_err(|e| e.to_string())?
}

/// Mumble servers on the local network: they announce `_mumble._tcp` over mDNS (Bonjour), as the
/// official client finds them. Blocks for `wait`.
fn browse_lan(wait: Duration) -> Result<Vec<LanServer>, String> {
    const SERVICE: &str = "_mumble._tcp.local.";
    let mdns = mdns_sd::ServiceDaemon::new().map_err(|e| e.to_string())?;
    let events = mdns.browse(SERVICE).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + wait;
    let mut found: Vec<LanServer> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else { break };
        let mdns_sd::ServiceEvent::ServiceResolved(service) = event else { continue };
        // An IPv4 address connects without the mDNS name resolver that not every system has.
        let Some(ip) = service.get_addresses_v4().into_iter().next() else { continue };
        let (host, port) = (ip.to_string(), service.get_port());
        if found.iter().any(|s| s.host == host && s.port == port) {
            continue;
        }
        let full = service.get_fullname();
        let name = full.strip_suffix(&format!(".{SERVICE}")).unwrap_or(full).to_owned();
        found.push(LanServer { name, host, port });
    }
    let _ = mdns.shutdown();
    Ok(found)
}

#[cfg(test)]
mod tests {
    /// Needs a Mumble server on the local network: `cargo test -p susurro-desktop -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn finds_lan_servers() {
        let found = super::browse_lan(std::time::Duration::from_secs(3)).unwrap();
        for s in &found {
            println!("found {} at {}:{}", s.name, s.host, s.port);
        }
        assert!(!found.is_empty());
    }
}

#[tauri::command]
async fn audio_devices() -> Devices {
    audio::devices()
}

/// Volumes apply at once; a changed device is reopened without reconnecting.
#[tauri::command]
async fn set_audio(state: State<'_, AppState>, audio: AudioSettings) -> Result<(), String> {
    match state.lock().as_ref() {
        Some(live) => live.audio.configure(&audio),
        None => Ok(()), // Saved by the UI and used at the next connect.
    }
}

/// Sent to the UI on the `update` channel, like a core `Update`.
#[derive(Clone, Serialize)]
struct TrayAction {
    #[serde(rename = "type")]
    kind: &'static str,
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// The tray menu items, so the UI can set their texts in its language.
struct TrayItems(Vec<MenuItem<tauri::Wry>>);

/// Texts for the tray menu items, in menu order (show, mute, quit).
#[tauri::command]
fn set_tray_texts(items: State<'_, TrayItems>, texts: Vec<String>) {
    for (item, text) in items.0.iter().zip(texts) {
        let _ = item.set_text(text);
    }
}

/// Tray icon with a menu. Linux sends no click events for the icon itself, so every action is
/// in the menu. English until the UI sends its texts.
fn tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItemBuilder::with_id("show", "Show Susurro").build(app)?;
    let mute = MenuItemBuilder::with_id("mute", "Mute / unmute the microphone").build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "Quit").build(app)?;
    let menu = MenuBuilder::new(app).items(&[&show, &mute]).separator().items(&[&quit]).build()?;
    let mut builder = TrayIconBuilder::with_id("main").menu(&menu).tooltip("Susurro").on_menu_event(
        |app, event| match event.id().as_ref() {
            "show" => show_window(app),
            // The UI knows the current mute state, so it does the toggle.
            "mute" => {
                let _ = app.emit("update", TrayAction { kind: "tray_mute" });
            }
            "quit" => {
                if let Some(live) = app.state::<AppState>().lock().take() {
                    let _ = live.session.apply(Command::Disconnect);
                }
                app.exit(0);
            }
            _ => {}
        },
    );
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    app.manage(TrayItems(vec![show, mute, quit]));
    Ok(())
}

fn main() {
    tauri::Builder::default()
        // Also gives the webview the web Notification API, which the UI already uses.
        .plugin(tauri_plugin_notification::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![connect, send, talk, test_mic, discover_servers, set_tray_texts, audio_devices, set_audio, mic_level, voice_detected])
        .setup(|app| Ok(tray(app)?))
        .on_window_event(|window, event| {
            // After a connection, closing the window keeps the voice running in the tray;
            // "Quit" in the tray menu quits.
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.state::<AppState>().lock().is_some()
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("failed to start Susurro");
}
