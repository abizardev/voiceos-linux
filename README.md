# VoiceOS Linux — Dictation Mode

A Linux recreation of VoiceOS Dictation Mode. Rust (Tauri v2) backend and UI, no Electron, no VoiceOS cloud account. Speech is streamed directly from your machine to Deepgram using your own API key.

## What it does

- Real-time dictation with Deepgram `nova-3` (interim results, smart formatting, punctuation, VAD).
- Global shortcut `Ctrl + Shift + Space` starts and stops dictation.
- Small floating pill (logo + waveform) sits at the bottom center while recording. Live partial text appears in the dashboard card, never in the pill.
- Text is inserted at the cursor using clipboard + synthetic paste (`xdotool` on X11, `wtype` / `ydotool` on Wayland). When no input backend is available the transcript stays on the clipboard.
- Local History, Dictionary (sent as Deepgram `keyterm`s), polish styles (`none` / `light` / `polished` / `ai`), language and microphone settings.
- AI Polish: optional OpenAI-compatible `/chat/completions` cleanup with an editable system prompt (tested with Groq `openai/gpt-oss-20b`). Falls back to local `polished` if the AI call fails.
- Data lives in `~/.config/voiceos-linux/store.json` (mode 600). Network calls go only to Deepgram (speech) and the AI endpoint you configure (only when style is `ai`).

## Requirements

- Linux desktop with X11 or Wayland and a microphone.
- Rust 1.80+ (toolchain in `~/.cargo/bin`).
- System packages for Tauri + audio (Debian/Ubuntu):
  ```bash
  sudo apt install libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libasound2-dev \
    libxdo-dev xdotool wl-clipboard wtype
  ```
- A Deepgram API key from https://console.deepgram.com.

## Run

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd voiceos-linux
cargo run --release
```

Or build a bundle:

```bash
cargo install tauri-cli --version "^2"
cargo tauri build
```

Set the key either in the first-run dialog / Settings, or export it:

```bash
export DEEPGRAM_API_KEY="..."
```

## Usage

1. Click **Start dictating** or press `Ctrl + Shift + Space`.
2. Speak. The pill shows the waveform; partial text appears in the Home card.
3. Press the shortcut again (or click **Stop dictating**).
4. Deepgram finalizes, the polish pass runs (local or AI), and the text is pasted at the cursor in the focused window.

## Testing without a microphone

Feed raw 16 kHz mono s16le PCM instead of the mic; the app streams it, stops, and inserts the result:

```bash
ffmpeg -i sample.wav -f s16le -ac 1 -ar 16000 sample.pcm
VOICEOS_INPUT_PCM=$PWD/sample.pcm cargo run
```

## Notes / differences from the macOS app

- No account, subscription, or WakoAI cloud. Deepgram handles speech; AI polish is optional and points at whatever OpenAI-compatible endpoint you configure.
- VoiceOS's server-side polish model and literal system prompt are not present in the macOS client. The default AI prompt here is reconstructed from VoiceOS's published behavior descriptions and examples (None / Light / Polished).
- Local polish is deterministic: filler removal, self-correction removal, repeat collapse, weekday/month capitalization, punctuation spacing. `AI Polish` adds LLM cleanup on top.
- Microphone capture uses the system input at its native rate and resamples to 16 kHz mono PCM16 for Deepgram.
- `Ctrl + Shift + Space` is a fixed global shortcut (the macOS app uses a bare `Fn` / `Ctrl+Shift` hold). Change it in `src/main.rs` if needed.
