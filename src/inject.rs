use std::env;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

/// Inserts text into the focused application.
/// Prefers clipboard + synthetic paste so long transcripts land in one keystroke.
/// Falls back to leaving the text on the clipboard when no input backend exists.
pub fn insert_text(text: &str) -> Result<InsertOutcome, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("clipboard: {e}"))?;
    let previous = clipboard.get_text().ok();
    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("clipboard write: {e}"))?;

    let pasted = paste_on_linux();

    if pasted {
        sleep(Duration::from_millis(350));
    }
    if let Some(prev) = previous {
        // Only restore when we actually pasted; otherwise keep the transcript on the clipboard.
        if pasted {
            let _ = clipboard.set_text(prev);
        }
    }
    Ok(InsertOutcome {
        method: if pasted { "paste" } else { "clipboard" },
    })
}

fn paste_on_linux() -> bool {
    let session = env::var("XDG_SESSION_TYPE").unwrap_or_default().to_lowercase();
    let has_wayland = env::var("WAYLAND_DISPLAY").map(|v| !v.is_empty()).unwrap_or(false);
    let has_x11 = env::var("DISPLAY").map(|v| !v.is_empty()).unwrap_or(false);

    let candidates: Vec<(&str, Vec<&str>)> = if session == "wayland" || (has_wayland && !has_x11) {
        vec![
            ("wtype", vec!["-M", "ctrl", "v"]),
            ("ydotool", vec!["key", "29:1", "47:1", "47:0", "29:0"]),
        ]
    } else {
        vec![
            ("xdotool", vec!["key", "--clearmodifiers", "ctrl+v"]),
            ("wtype", vec!["-M", "ctrl", "v"]),
            ("ydotool", vec!["key", "29:1", "47:1", "47:0", "29:0"]),
        ]
    };

    for (bin, args) in candidates {
        if which(bin).is_none() {
            continue;
        }
        if Command::new(bin)
            .args(&args)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn which(bin: &str) -> Option<std::path::PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|p| p.join(bin))
        .find(|p| p.is_file())
}

pub struct InsertOutcome {
    pub method: &'static str,
}

pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| format!("clipboard: {e}"))?;
    clipboard
        .set_text(text.to_string())
        .map_err(|e| format!("clipboard write: {e}"))
}
