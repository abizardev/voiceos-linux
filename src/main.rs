#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dictation;
mod inject;
mod store;

use store::{DictItem, HistoryItem, Persisted, Settings};
use std::sync::atomic::AtomicU64;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

pub struct AppState {
    pub store: Mutex<Persisted>,
    pub engine: Mutex<dictation::Engine>,
    pub next_session: AtomicU64,
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> Settings {
    state.store.lock().unwrap().settings.clone()
}

#[tauri::command]
fn save_settings(state: State<AppState>, settings: Settings) -> Result<Settings, String> {
    let mut db = state.store.lock().unwrap();
    let mut next = settings;
    next.polish_style = match next.polish_style.as_str() {
        "none" | "light" | "polished" | "ai" => next.polish_style,
        _ => "light".into(),
    };
    if next.language.trim().is_empty() {
        next.language = "en".into();
    }
    if next.model.trim().is_empty() {
        next.model = "nova-3".into();
    }
    db.settings = next.clone();
    db.save()?;
    Ok(next)
}

#[tauri::command]
fn get_dictionary(state: State<AppState>) -> Vec<DictItem> {
    state.store.lock().unwrap().dictionary.clone()
}

#[tauri::command]
fn add_dictionary(
    state: State<AppState>,
    text: String,
    description: String,
) -> Result<DictItem, String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("Keyword cannot be empty".into());
    }
    if text.chars().count() > 80 {
        return Err("Keyword is too long (max 80)".into());
    }
    let mut db = state.store.lock().unwrap();
    if db
        .dictionary
        .iter()
        .any(|d| d.text.eq_ignore_ascii_case(&text))
    {
        return Err("Keyword already exists".into());
    }
    let id = db.alloc_id();
    let item = DictItem {
        id,
        text,
        description: description.trim().to_string(),
    };
    db.dictionary.push(item.clone());
    db.save()?;
    Ok(item)
}

#[tauri::command]
fn delete_dictionary(state: State<AppState>, id: u64) -> Result<(), String> {
    let mut db = state.store.lock().unwrap();
    db.dictionary.retain(|d| d.id != id);
    db.save()
}

#[tauri::command]
fn get_history(state: State<AppState>) -> Vec<HistoryItem> {
    state.store.lock().unwrap().history.clone()
}

#[tauri::command]
fn delete_history(state: State<AppState>, id: u64) -> Result<(), String> {
    let mut db = state.store.lock().unwrap();
    db.history.retain(|h| h.id != id);
    db.save()
}

#[tauri::command]
fn clear_history(state: State<AppState>) -> Result<(), String> {
    let mut db = state.store.lock().unwrap();
    db.history.clear();
    db.save()
}

#[tauri::command]
fn list_microphones() -> Vec<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let mut names: Vec<String> = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for d in devices {
            if let Ok(name) = d.name() {
                if !name.trim().is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    names
}

#[tauri::command]
async fn dictation_start(app: AppHandle) -> Result<(), String> {
    dictation::start(app).await
}

#[tauri::command]
async fn dictation_stop(app: AppHandle) -> Result<(), String> {
    dictation::stop(app).await
}

#[tauri::command]
async fn dictation_toggle(app: AppHandle) -> Result<&'static str, String> {
    if dictation::is_active(&app) {
        dictation::stop(app).await?;
        Ok("stopped")
    } else {
        dictation::start(app).await?;
        Ok("started")
    }
}

#[tauri::command]
fn copy_text(text: String) -> Result<(), String> {
    inject::copy_to_clipboard(&text)
}

#[tauri::command]
fn api_key_configured(state: State<AppState>) -> bool {
    !state
        .store
        .lock()
        .unwrap()
        .settings
        .effective_api_key()
        .trim()
        .is_empty()
}

#[tauri::command]
fn runtime_info() -> serde_json::Value {
    serde_json::json!({
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "shortcut": "Ctrl+Shift+Space",
        "version": env!("CARGO_PKG_VERSION"),
    })
}

fn main() {
    // Exactly one rustls provider is compiled in (ring, via Cargo.toml); install it for WSS.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
    let handler_shortcut = shortcut;
    let last_toggle = std::sync::Arc::new(std::sync::Mutex::new(None::<std::time::Instant>));

    let app_state = AppState {
        store: Mutex::new(Persisted::load()),
        engine: Mutex::new(dictation::Engine::default()),
        next_session: AtomicU64::new(1),
    };

    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    if shortcut == &handler_shortcut && event.state() == ShortcutState::Pressed {
                        // Ignore key auto-repeat while the chord is held.
                        {
                            let now = std::time::Instant::now();
                            let mut last = last_toggle.lock().unwrap();
                            if let Some(prev) = *last {
                                if now.duration_since(prev).as_millis() < 250 {
                                    return;
                                }
                            }
                            *last = Some(now);
                        }
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let active = dictation::is_active(&app);
                            if active {
                                if let Err(e) = dictation::stop(app.clone()).await {
                                    let _ = app.emit(
                                        "dictation://state",
                                        serde_json::json!({"state": "error", "message": e}),
                                    );
                                }
                            } else if let Err(e) = dictation::start(app.clone()).await {
                                let _ = app.emit(
                                    "dictation://state",
                                    serde_json::json!({"state": "error", "message": e}),
                                );
                            }
                        });
                    }
                })
                .build(),
        )
        .manage(app_state)
        .setup(move |app| {
            if let Err(e) = app.global_shortcut().register(shortcut) {
                // Wayland sessions may not expose X11 global grabs; the UI button still works.
                eprintln!("[voiceos] could not register Ctrl+Shift+Space: {e}");
            }
            // Pill starts hidden; config already sets visible=false.
            dictation::position_pill(app.handle());
            if let Some(pill) = app.get_webview_window("pill") {
                let _ = pill.hide();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            get_dictionary,
            add_dictionary,
            delete_dictionary,
            get_history,
            delete_history,
            clear_history,
            list_microphones,
            dictation_start,
            dictation_stop,
            dictation_toggle,
            runtime_info,
            copy_text,
            api_key_configured,
        ])
        .on_window_event(|window, event| {
            // The pill is hidden, not closed; quitting the main window must end the app.
            if window.label() == "main" && matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                window.app_handle().exit(0);
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running VoiceOS");
}
