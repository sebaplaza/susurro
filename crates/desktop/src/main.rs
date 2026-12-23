//! Desktop app: the shared Svelte UI talks to the core through three commands, and every core
//! `Update` reaches the UI as the `update` event.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Mutex, MutexGuard};

use susurro_core::audio::{self, Audio, AudioSettings, Devices};
use susurro_core::{Command, Config, Session};
use tauri::{AppHandle, Emitter, State};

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

fn main() {
    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![connect, send, talk, test_mic, audio_devices, set_audio, mic_level, voice_detected])
        .run(tauri::generate_context!())
        .expect("failed to start Susurro");
}
