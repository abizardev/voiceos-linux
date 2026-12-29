use crate::inject;
use crate::store::{default_ai_base, default_ai_model, default_ai_prompt, DictItem, HistoryItem, Settings};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::mpsc::Receiver as StdReceiver;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::connect_async;

pub enum Cmd {
    Audio(Vec<u8>),
    Stop,
    CaptureError(String),
}

pub struct Session {
    pub id: u64,
    pub stop_tx: UnboundedSender<Cmd>,
    pub thread_stop: std::sync::mpsc::Sender<()>,
    pub task: tauri::async_runtime::JoinHandle<()>,
}

#[derive(Default)]
pub struct Engine {
    pub session: Option<Session>,
}

pub async fn start(app: AppHandle) -> Result<(), String> {
    let state = app.state::<crate::AppState>();
    {
        let engine = state.engine.lock().unwrap();
        if engine.session.is_some() {
            return Err("Already recording".into());
        }
    }

    let (settings, dictionary) = {
        let db = state.store.lock().unwrap();
        (db.settings.clone(), db.dictionary.clone())
    };
    if settings.effective_api_key().trim().is_empty() {
        return Err("Deepgram API key missing. Open Settings and paste your key.".into());
    }

    let sid = state.next_session.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (tx, rx) = unbounded_channel::<Cmd>();
    let (thread_stop, thread_stop_rx) = std::sync::mpsc::channel::<()>();

    let capture_tx = tx.clone();
    let mic = settings.mic_device.clone();
    // Optional deterministic input for testing without a microphone: raw s16le 16 kHz mono PCM.
    if let Ok(path) = std::env::var("VOICEOS_INPUT_PCM") {
        drop(thread_stop_rx);
        std::thread::spawn(move || {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    for chunk in bytes.chunks(3200) {
                        let _ = capture_tx.send(Cmd::Audio(chunk.to_vec()));
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                Err(e) => {
                    let _ = capture_tx.send(Cmd::CaptureError(format!("Input file: {e}")));
                }
            }
            let _ = capture_tx.send(Cmd::Stop);
        });
    } else {
        std::thread::spawn(move || capture_audio(capture_tx, thread_stop_rx, mic));
    }

    // Gate the task until the session is registered, so a fast failure cannot
    // clear the engine entry before start() stores it.
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
    let app_task = app.clone();
    let task = tauri::async_runtime::spawn(async move {
        let _ = gate_rx.await;
        let outcome = futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
            run_session(app_task.clone(), settings, dictionary, rx),
        ))
        .await
        .unwrap_or_else(|_| Err("Dictation worker stopped unexpectedly".into()));
        let failed = outcome.is_err();
        if let Err(err) = outcome {
            let _ = app_task.emit(
                "dictation://state",
                json!({"state": "error", "message": err}),
            );
            show_pill(&app_task);
        }
        // Release the engine slot immediately so the next dictation can start
        // while the pill is still showing its result.
        {
            let st = app_task.state::<crate::AppState>();
            let mut engine = st.engine.lock().unwrap();
            if engine.session.as_ref().map(|s| s.id) == Some(sid) {
                engine.session = None;
            }
        }
        let ms = if failed { 2200 } else { 1400 };
        tokio::time::sleep(Duration::from_millis(ms)).await;
        hide_pill_if_idle(&app_task);
    });

    state.engine.lock().unwrap().session = Some(Session {
        id: sid,
        stop_tx: tx,
        thread_stop,
        task,
    });
    let _ = gate_tx.send(());

    show_pill(&app);
    let _ = app.emit(
        "dictation://state",
        json!({"state": "recording", "message": "Listening…"}),
    );
    let _ = app.emit("dictation://partial", json!({"text": ""}));
    Ok(())
}

pub async fn stop(app: AppHandle) -> Result<(), String> {
    let state = app.state::<crate::AppState>();
    let session = {
        let mut engine = state.engine.lock().unwrap();
        engine.session.take()
    };
    let Some(session) = session else {
        return Ok(());
    };
    let _ = app.emit(
        "dictation://state",
        json!({"state": "transcribing", "message": "Transcribing…"}),
    );
    let _ = session.stop_tx.send(Cmd::Stop);
    let _ = session.thread_stop.send(());
    match tokio::time::timeout(Duration::from_secs(15), session.task).await {
        Ok(_) => Ok(()),
        Err(_) => Err("Timed out waiting for Deepgram to finalize".into()),
    }
}

pub fn is_active(app: &AppHandle) -> bool {
    let state = app.state::<crate::AppState>();
    let engine = state.engine.lock().unwrap();
    engine.session.is_some()
}

pub fn position_pill(app: &AppHandle) {
    if let Some(pill) = app.get_webview_window("pill") {
        let _ = pill.set_size(tauri::LogicalSize::new(196.0, 54.0));
        if let Ok(Some(monitor)) = pill.primary_monitor() {
            let scale = monitor.scale_factor();
            let w = 196.0 * scale;
            let h = 54.0 * scale;
            let x = ((monitor.size().width as f64 - w) / 2.0).max(0.0) as i32;
            let y = (monitor.size().height as f64 - h - 44.0 * scale).max(0.0) as i32;
            let _ = pill.set_position(tauri::PhysicalPosition::new(x, y));
        }
    }
}

pub fn show_pill(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("pill") {
        let _ = win.show();
    }
    // Apply size/position after mapping; some X11 setups ignore geometry on hidden windows.
    position_pill(app);
}

pub fn hide_pill_if_idle(app: &AppHandle) {
    if is_active(app) {
        return;
    }
    if let Some(win) = app.get_webview_window("pill") {
        let _ = win.hide();
    }
}

async fn run_session(
    app: AppHandle,
    settings: Settings,
    dictionary: Vec<DictItem>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Cmd>,
) -> Result<(), String> {
    let started = Instant::now();
    let url = build_url(&settings, &dictionary)?;
    let key = settings.effective_api_key();
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|e| format!("request: {e}"))?;
    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Token {}", key.trim()))
            .map_err(|e| format!("api key header: {e}"))?,
    );

    let (ws, _) = tokio::time::timeout(Duration::from_secs(12), connect_async(request))
        .await
        .map_err(|_| "Deepgram connection timed out".to_string())?
        .map_err(|e| format!("Deepgram connection failed: {e}"))?;
    let (mut write, mut read) = ws.split();

    let mut finals: Vec<String> = Vec::new();
    let mut interim = String::new();
    let mut got_audio = false;
    let mut keepalive = tokio::time::interval(Duration::from_secs(8));
    keepalive.tick().await;
    let audio_deadline = tokio::time::sleep(Duration::from_secs(4));
    tokio::pin!(audio_deadline);

    // Phase 1: stream audio until Stop.
    loop {
        tokio::select! {
            cmd = rx.recv() => match cmd {
                Some(Cmd::Audio(buf)) => {
                    got_audio = true;
                    if !buf.is_empty() {
                        if let Err(e) = write.send(Message::Binary(buf.into())).await {
                            return Err(format!("Deepgram send failed: {e}"));
                        }
                    }
                }
                Some(Cmd::Stop) => break,
                Some(Cmd::CaptureError(e)) => return Err(e),
                None => break,
            },
            msg = read.next() => match msg {
                Some(Ok(m)) => handle_dg_message(m, &mut finals, &mut interim, &app)?,
                Some(Err(e)) => return Err(format!("Deepgram socket error: {e}")),
                None => break,
            },
            _ = &mut audio_deadline, if !got_audio => {
                return Err("No audio from the microphone. Check your input device.".into());
            },
            _ = keepalive.tick() => {
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    write.send(Message::Text(r#"{"type":"KeepAlive"}"#.into())),
                ).await;
            }
        }
    }

    // Phase 2: flush and drain final results. Bounded so a stalled socket cannot hang Stop.
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        write.send(Message::Text(r#"{"type":"Finalize"}"#.into())),
    ).await;
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        write.send(Message::Text(r#"{"type":"CloseStream"}"#.into())),
    ).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match tokio::time::timeout_at(deadline, read.next()).await {
            Ok(Some(Ok(m))) => handle_dg_message(m, &mut finals, &mut interim, &app)?,
            _ => break,
        }
    }
    drop(write);

    let raw = finals.join(" ").trim().to_string();
    if raw.is_empty() {
        return Err("No speech detected".into());
    }
    let mut polished_by = "local";
    let text = if settings.polish_style == "ai" {
        match polish_with_ai(&settings, &raw).await {
            Ok(text) if !text.trim().is_empty() => {
                polished_by = "ai";
                text.trim().to_string()
            }
            Ok(_) => {
                eprintln!("[voiceos] AI polish returned empty text; using local polished style");
                polish_transcript(&raw, "polished")
            }
            Err(e) => {
                eprintln!("[voiceos] AI polish failed ({e}); using local polished style");
                polish_transcript(&raw, "polished")
            }
        }
    } else {
        polish_transcript(&raw, &settings.polish_style)
    };
    let words = text.split_whitespace().count() as u32;
    let duration_ms = started.elapsed().as_millis() as u64;

    let insertion = inject::insert_text(&text);
    let (inserted, method, insert_error) = match insertion {
        Ok(outcome) => (true, outcome.method.to_string(), None),
        Err(e) => (false, "none".to_string(), Some(e)),
    };

    let created_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    {
        let st = app.state::<crate::AppState>();
        let mut db = st.store.lock().unwrap();
        let id = db.alloc_id();
        db.history.insert(
            0,
            HistoryItem {
                id,
                raw: raw.clone(),
                text: text.clone(),
                created_at_ms,
                duration_ms,
                language: settings.language.clone(),
                words,
            },
        );
        db.history.truncate(500);
        let _ = db.save();
    }

    let _ = app.emit(
        "dictation://result",
        json!({
            "raw": raw,
            "text": text,
            "words": words,
            "duration_ms": duration_ms,
            "inserted": inserted,
            "method": method,
            "error": insert_error,
            "polish_style": settings.polish_style,
            "polished_by": polished_by,
        }),
    );
    let _ = app.emit(
        "dictation://state",
        json!({"state": "idle", "message": if inserted { "Inserted" } else { "Copied" }}),
    );

    Ok(())
}

fn handle_dg_message(
    msg: Message,
    finals: &mut Vec<String>,
    interim: &mut String,
    app: &AppHandle,
) -> Result<(), String> {
    let Message::Text(text) = msg else {
        return Ok(());
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(());
    };
    match value.get("type").and_then(|v| v.as_str()) {
        Some("Results") => {}
        Some("Error") => {
            let message = value
                .get("description")
                .or_else(|| value.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("Deepgram reported an error");
            return Err(format!("Deepgram: {message}"));
        }
        _ => return Ok(()),
    }
    let Some(transcript) = value
        .pointer("/channel/alternatives/0/transcript")
        .and_then(|v| v.as_str())
    else {
        return Ok(());
    };
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return Ok(());
    }
    let is_final = value.get("is_final").and_then(|v| v.as_bool()).unwrap_or(false);
    if is_final {
        if finals.last().map(|s| s.as_str()) != Some(transcript) {
            finals.push(transcript.to_string());
        }
        interim.clear();
    } else {
        *interim = transcript.to_string();
    }
    let mut preview = finals.join(" ");
    if !interim.is_empty() {
        if !preview.is_empty() {
            preview.push(' ');
        }
        preview.push_str(interim);
    }
    let _ = app.emit("dictation://partial", json!({"text": preview}));
    Ok(())
}

fn build_url(settings: &Settings, dictionary: &[DictItem]) -> Result<url::Url, String> {
    let mut url = url::Url::parse("wss://api.deepgram.com/v1/listen").map_err(|e| e.to_string())?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("model", settings.model.trim());
        q.append_pair("language", settings.language.trim());
        q.append_pair("encoding", "linear16");
        q.append_pair("sample_rate", "16000");
        q.append_pair("channels", "1");
        q.append_pair("interim_results", "true");
        q.append_pair("punctuate", "true");
        q.append_pair("smart_format", "true");
        q.append_pair("endpointing", "500");
        q.append_pair("utterance_end_ms", "1000");
        q.append_pair("vad_events", "true");
        if settings.language.trim().starts_with("en") {
            for item in dictionary.iter().take(50) {
                let term = item.text.trim();
                if !term.is_empty() && term.len() <= 40 {
                    q.append_pair("keyterm", term);
                }
            }
        }
    }
    Ok(url)
}

pub fn polish_transcript(raw: &str, style: &str) -> String {
    let style = style.trim().to_lowercase();
    if style == "none" {
        return raw.trim().to_string();
    }
    let fillers = ["um", "uh", "uhm", "erm", "er", "ah", "mm", "hmm"];
    let mut tokens: Vec<String> = Vec::new();
    for token in raw.split_whitespace() {
        let clean = clean_word(token);
        if fillers.contains(&clean.as_str()) {
            continue;
        }
        // "you know" is filler in polished mode.
        if style == "polished" && clean == "you" && tokens.last().map(|t| clean_word(t) == "know").unwrap_or(false) {
            tokens.pop();
            continue;
        }
        tokens.push(token.to_string());
    }

    // Remove self-corrections: "thursday no wait friday" -> "Friday".
    let correction_markers: &[(&str, &str)] = &[
        ("no", "wait"),
        ("wait", "no"),
        ("i", "mean"),
        ("or", "rather"),
        ("no", "actually"),
        ("actually", "no"),
    ];
    let mut cleaned: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let cur = clean_word(&tokens[i]);
        let next = tokens.get(i + 1).map(|t| clean_word(t)).unwrap_or_default();
        let is_correction = correction_markers
            .iter()
            .any(|(a, b)| cur == *a && next == *b)
            || (cur == "sorry" && i > 0 && i + 1 < tokens.len());
        if is_correction {
            cleaned.pop();
            i += if cur == "sorry" { 1 } else { 2 };
            continue;
        }
        cleaned.push(tokens[i].clone());
        i += 1;
    }

    // Collapse repeats such as "so so".
    let mut deduped: Vec<String> = Vec::new();
    for token in cleaned {
        if let Some(prev) = deduped.last() {
            if clean_word(prev) == clean_word(&token) && !clean_word(&token).is_empty() {
                continue;
            }
        }
        deduped.push(token);
    }

    // Proper nouns we can fix without an LLM.
    let proper = [
        "monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday",
        "january", "february", "march", "april", "may", "june", "july", "august",
        "september", "october", "november", "december",
    ];
    let fixed: Vec<String> = deduped
        .into_iter()
        .map(|token| {
            let lc = clean_word(&token);
            if lc == "i" {
                return "I".to_string();
            }
            if lc.starts_with("i'") {
                let mut chars = token.chars();
                chars.next();
                return format!("I{}", chars.as_str());
            }
            if proper.contains(&lc.as_str()) {
                return capitalize_noun(&token, &lc);
            }
            token
        })
        .collect();

    let mut s = collapse_spaces(&fixed.join(" "));
    if s.is_empty() {
        return s;
    }
    s = capitalize_sentences(&s);
    if style == "polished" {
        s = s
            .replace(" ,", ",")
            .replace(" .", ".")
            .replace(" ?", "?")
            .replace(" !", "!");
    }
    if s.chars().last().map(|c| c.is_alphanumeric()).unwrap_or(false) {
        s.push('.');
    }
    s
}

fn clean_word(token: &str) -> String {
    token
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn capitalize_noun(token: &str, lower: &str) -> String {
    let mut title_case = String::with_capacity(token.len());
    let mut started = false;
    for ch in token.chars() {
        if ch.is_alphabetic() && !started {
            started = true;
            title_case.extend(ch.to_uppercase());
        } else if ch.is_alphabetic() {
            title_case.extend(ch.to_lowercase());
        } else {
            title_case.push(ch);
        }
    }
    if title_case.to_lowercase().starts_with(lower) {
        title_case
    } else {
        token.to_string()
    }
}

fn collapse_spaces(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn capitalize_sentences(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut capitalize_next = true;
    for ch in s.chars() {
        if capitalize_next && ch.is_alphabetic() {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            capitalize_next = false;
        } else {
            out.push(ch);
            if matches!(ch, '.' | '!' | '?') {
                capitalize_next = true;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Microphone capture
// ---------------------------------------------------------------------------

fn capture_audio(tx: UnboundedSender<Cmd>, stop_rx: StdReceiver<()>, device_name: String) {
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    let device = if device_name.trim().is_empty() {
        host.default_input_device()
    } else {
        host.input_devices()
            .ok()
            .and_then(|mut it| it.find(|d| d.name().map(|n| n == device_name).unwrap_or(false)))
            .or_else(|| host.default_input_device())
    };
    let Some(device) = device else {
        let _ = tx.send(Cmd::CaptureError("No microphone found".into()));
        return;
    };
    let supported = match device.default_input_config() {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(Cmd::CaptureError(format!("Microphone config: {e}")));
            return;
        }
    };
    let sample_format = supported.sample_format();
    let input_rate = supported.sample_rate().0 as f64;
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels as usize;
    let ratio = input_rate / 16000.0;

    let build_result = match sample_format {
        cpal::SampleFormat::F32 => {
            build_stream::<f32>(&device, &config, channels, ratio, tx.clone(), stop_rx)
        }
        cpal::SampleFormat::I16 => {
            build_stream::<i16>(&device, &config, channels, ratio, tx.clone(), stop_rx)
        }
        cpal::SampleFormat::U16 => {
            build_stream::<u16>(&device, &config, channels, ratio, tx.clone(), stop_rx)
        }
        other => Err(format!("Unsupported microphone sample format: {other:?}")),
    };
    if let Err(e) = build_result {
        let _ = tx.send(Cmd::CaptureError(e));
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    ratio: f64,
    tx: UnboundedSender<Cmd>,
    stop_rx: StdReceiver<()>,
) -> Result<(), String>
where
    T: cpal::Sample + cpal::SizedSample + Send + 'static,
    f32: cpal::FromSample<T>,
{
    use cpal::traits::{DeviceTrait, StreamTrait};

    let err_tx = tx.clone();
    let mut accumulator = 0.0f64;
    let step = if ratio > 0.0 { ratio } else { 1.0 };

    let stream = device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _| {
                if data.is_empty() {
                    return;
                }
                let mut pcm: Vec<i16> = Vec::with_capacity(data.len() / channels);
                for frame in data.chunks(channels) {
                    let mut sum = 0.0f32;
                    for sample in frame {
                        let v: f32 = cpal::Sample::to_sample::<f32>(*sample);
                        sum += v;
                    }
                    let mono = sum / frame.len().max(1) as f32;
                    accumulator += 1.0;
                    if accumulator >= step {
                        accumulator -= step;
                        let clamped = mono.clamp(-1.0, 1.0);
                        pcm.push((clamped * i16::MAX as f32) as i16);
                    }
                }
                if pcm.is_empty() {
                    return;
                }
                let mut bytes = Vec::with_capacity(pcm.len() * 2);
                for sample in pcm {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                let _ = tx.send(Cmd::Audio(bytes));
            },
            move |err| {
                let _ = err_tx.send(Cmd::CaptureError(format!("Microphone error: {err}")));
            },
            None,
        )
        .map_err(|e| format!("Microphone stream: {e}"))?;

    stream.play().map_err(|e| format!("Microphone start: {e}"))?;
    // Keep the stream alive until the session drops the stop sender or signals stop.
    let _ = stop_rx.recv();
    drop(stream);
    Ok(())
}

async fn polish_with_ai(settings: &Settings, raw: &str) -> Result<String, String> {
    let key = settings.effective_ai_key();
    if key.trim().is_empty() {
        return Err("AI API key missing".into());
    }
    let base = settings.ai_base_url.trim();
    let base = if base.is_empty() { default_ai_base() } else { base.trim_end_matches('/').to_string() };
    let url = if base.ends_with("/chat/completions") {
        base
    } else {
        format!("{base}/chat/completions")
    };
    let model = settings.ai_model.trim();
    let model = if model.is_empty() { default_ai_model() } else { model.to_string() };
    let prompt = settings.ai_system_prompt.trim();
    let prompt = if prompt.is_empty() { default_ai_prompt() } else { prompt.to_string() };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|e| format!("AI HTTP client: {e}"))?;
    let response = client
        .post(&url)
        .bearer_auth(key.trim())
        .header("User-Agent", "voiceos-linux/0.1")
        .json(&serde_json::json!({
            "model": model,
            "temperature": 0.2,
            "messages": [
                {"role": "system", "content": prompt},
                {"role": "user", "content": raw}
            ]
        }))
        .send()
        .await
        .map_err(|e| format!("AI request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let short: String = body.chars().take(200).collect();
        return Err(format!("AI API HTTP {status}: {short}"));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("AI response JSON: {e}"))?;
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "AI response had no choices[0].message.content".to_string())?;
    Ok(clean_ai_output(content))
}

fn clean_ai_output(content: &str) -> String {
    let mut text = content.trim().to_string();
    if text.starts_with("```") && text.ends_with("```") && text.len() >= 6 {
        text = text.trim_matches('`').trim().to_string();
        if let Some((first, rest)) = text.split_once('\n') {
            if first.split_whitespace().count() == 1 && !first.contains(' ') {
                text = rest.trim().to_string();
            }
        }
    }
    for (open, close) in [('"', '"'), ('\u{201c}', '\u{201d}'), ('\'', '\'')] {
        let chars: Vec<char> = text.chars().collect();
        if chars.len() > 1 && chars[0] == open && chars[chars.len() - 1] == close {
            text = chars[1..chars.len() - 1].iter().collect::<String>().trim().to_string();
            break;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::polish_transcript;

    #[test]
    fn none_keeps_raw() {
        assert_eq!(polish_transcript(" um hello world ", "none"), "um hello world");
    }

    #[test]
    fn light_removes_fillers_self_corrections_and_repeats() {
        // Mirrors VoiceOS's published Light example.
        assert_eq!(
            polish_transcript(
                "Um so the meeting got moved to thursday no wait friday so so we should uh prep the deck before that.",
                "light"
            ),
            "So the meeting got moved to Friday so we should prep the deck before that."
        );
    }

    #[test]
    fn polished_tidies_punctuation_spacing() {
        assert_eq!(
            polish_transcript("um i think , this is fine", "polished"),
            "I think, this is fine."
        );
    }

    #[test]
    fn ai_output_strips_wrapping_quotes_and_fences() {
        assert_eq!(super::clean_ai_output("  \"Hello there.\"  "), "Hello there.");
        assert_eq!(super::clean_ai_output("```text\nHello there.\n```"), "Hello there.");
    }

    #[test]
    fn empty_after_filler_removal_is_safe() {
        assert_eq!(polish_transcript("um uh", "light"), "");
    }
}
