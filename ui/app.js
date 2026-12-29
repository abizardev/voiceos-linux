/* VoiceOS Linux — dictation dashboard */
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const state = {
  settings: null,
  dictionary: [],
  history: [],
  dictation: "idle",
};

const $ = (id) => document.getElementById(id);
const el = (tag, cls, text) => {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
};

function toast(message, isError = false) {
  const node = $("toast");
  node.textContent = message;
  node.classList.toggle("error", isError);
  node.classList.add("show");
  clearTimeout(toast._t);
  toast._t = setTimeout(() => node.classList.remove("show"), 2600);
}

function fmtDate(ms) {
  const d = new Date(ms);
  return d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

function timeSavedSeconds() {
  const words = state.history.reduce((n, h) => n + (h.words || 0), 0);
  // Typing ~55 wpm, speaking ~220 wpm: saved time = words * (60/55 - 60/220) seconds.
  return Math.round(words * (60 / 55 - 60 / 220));
}

function fmtMinutes(seconds) {
  if (seconds < 60) return "0<small>m</small>";
  const mins = Math.round(seconds / 60);
  if (mins < 60) return `${mins}<small>m</small>`;
  return `${Math.floor(mins / 60)}<small>h</small> ${mins % 60}<small>m</small>`;
}

function renderHome() {
  const sessions = state.history.length;
  const words = state.history.reduce((n, h) => n + (h.words || 0), 0);
  $("statSessions").textContent = String(sessions);
  $("statWords").textContent = words.toLocaleString();
  $("statTime").innerHTML = fmtMinutes(timeSavedSeconds());

  const list = $("recentList");
  list.replaceChildren();
  if (!state.history.length) {
    list.append(el("div", "empty", "No dictations yet. Press Ctrl + Shift + Space and say something."));
    return;
  }
  for (const item of state.history.slice(0, 3)) list.append(historyRow(item, false));
}

function historyRow(item, withDelete = true) {
  const row = el("div", "row-card");
  const icon = el("div", "row-icon", "Aa");
  const main = el("div", "row-main");
  const title = el("div", "row-title", item.text || item.raw || "Empty");
  title.title = item.text || item.raw || "";
  const sub = el("div", "row-sub", `${fmtDate(item.created_at_ms)} · ${item.words || 0} words · ${(item.duration_ms / 1000).toFixed(1)}s${item.language ? " · " + item.language : ""}`);
  main.append(title, sub);
  const actions = el("div", "row-actions");

  const copy = el("button", "icon-btn");
  copy.title = "Copy text";
  copy.innerHTML = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/></svg>';
  copy.onclick = async () => {
    try {
      await invoke("copy_text", { text: item.text || item.raw || "" });
      toast("Copied to clipboard");
    } catch (e) {
      toast(String(e), true);
    }
  };
  actions.append(copy);

  if (withDelete) {
    const del = el("button", "icon-btn");
    del.title = "Delete";
    del.innerHTML = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M4 7h16"/><path d="M9 7V5h6v2"/><path d="M6 7l1 13h10l1-13"/></svg>';
    del.onclick = async () => {
      try {
        await invoke("delete_history", { id: item.id });
        await reloadData();
        toast("Dictation deleted");
      } catch (e) {
        toast(String(e), true);
      }
    };
    actions.append(del);
  }
  row.append(icon, main, actions);
  return row;
}

function renderDictionary() {
  const list = $("dictList");
  list.replaceChildren();
  if (!state.dictionary.length) {
    list.append(el("div", "empty", "No keywords yet. Add names and products so they are spelled right."));
    return;
  }
  for (const item of state.dictionary) {
    const row = el("div", "row-card");
    const icon = el("div", "row-icon", "K");
    const main = el("div", "row-main");
    main.append(el("div", "row-title", item.text), el("div", "row-sub", item.description || "Keyterm sent to Deepgram"));
    const actions = el("div", "row-actions");
    const del = el("button", "icon-btn");
    del.title = "Remove";
    del.innerHTML = '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M4 7h16"/><path d="M9 7V5h6v2"/><path d="M6 7l1 13h10l1-13"/></svg>';
    del.onclick = async () => {
      try {
        await invoke("delete_dictionary", { id: item.id });
        await reloadData();
        toast("Keyword removed");
      } catch (e) {
        toast(String(e), true);
      }
    };
    actions.append(del);
    row.append(icon, main, actions);
    list.append(row);
  }
}

function renderHistory() {
  const list = $("historyList");
  list.replaceChildren();
  if (!state.history.length) {
    list.append(el("div", "empty", "Your dictations will appear here."));
    return;
  }
  for (const item of state.history) list.append(historyRow(item, true));
}

function applySettings() {
  const s = state.settings || {};
  $("apiKey").value = s.api_key || "";
  $("model").value = s.model || "nova-3";
  const lang = s.language || "en";
  if (![...$("language").options].some((o) => o.value === lang)) {
    const opt = document.createElement("option");
    opt.value = lang;
    opt.textContent = lang;
    $("language").append(opt);
  }
  $("language").value = lang;
  $("contextAwareness").checked = s.context_awareness !== false;
  $("aiBaseUrl").value = s.ai_base_url || "";
  $("aiModel").value = s.ai_model || "";
  $("aiApiKey").value = s.ai_api_key || "";
  $("aiSystemPrompt").value = s.ai_system_prompt || "";
  $("micDevice").value = s.mic_device || "";
  $("heroModel").textContent = s.model || "nova-3";
  document.querySelectorAll("#polishSegmented .segment").forEach((b) => {
    b.classList.toggle("active", b.dataset.style === (s.polish_style || "light"));
  });
}

async function loadMics() {
  try {
    const mics = await invoke("list_microphones");
    const select = $("micDevice");
    const current = state.settings?.mic_device || "";
    select.replaceChildren(new Option("System default", ""));
    for (const name of mics) select.append(new Option(name, name));
    if (current && ![...select.options].some((o) => o.value === current)) {
      select.append(new Option(current + " (unavailable)", current));
    }
    select.value = current;
    $("micHint").textContent = mics.length ? `${mics.length} input device${mics.length === 1 ? "" : "s"} found.` : "No microphone detected right now. On a Linux desktop, PipeWire or ALSA input should be available.";
  } catch (e) {
    $("micHint").textContent = "Could not list microphones: " + e;
  }
}

async function reloadData() {
  const [settings, dictionary, history] = await Promise.all([
    invoke("get_settings"),
    invoke("get_dictionary"),
    invoke("get_history"),
  ]);
  state.settings = settings;
  state.dictionary = dictionary;
  state.history = history;
  applySettings();
  renderHome();
  renderDictionary();
  renderHistory();
}

function setDictationState(next, message = "") {
  state.dictation = next;
  const dot = $("stateDot");
  const text = $("stateText");
  const btn = $("toggleBtn");
  const label = $("toggleLabel");
  const orb = $("orb");
  dot.className = "status-dot " + next;
  orb.classList.toggle("recording", next === "recording");
  const recording = next === "recording";
  const busy = next === "transcribing";
  btn.classList.toggle("recording", recording);
  btn.disabled = busy;
  label.textContent = recording ? "Stop dictating" : busy ? "Transcribing…" : next === "error" ? "Try again" : "Start dictating";
  if (next === "recording") {
    text.innerHTML = "<strong>Listening…</strong> Speak naturally. " + (message || "Press stop or the shortcut when done.");
  } else if (next === "transcribing") {
    text.innerHTML = "<strong>Transcribing…</strong> Finishing with Deepgram and polishing your text.";
  } else if (next === "error") {
    text.innerHTML = "<strong>Something went wrong.</strong> " + escapeHtml(message);
  } else if (next === "idle" && message) {
    text.innerHTML = "<strong>" + escapeHtml(message) + ".</strong> Press Ctrl + Shift + Space to dictate again.";
  } else {
    text.innerHTML = "<strong>Ready.</strong> Press Ctrl + Shift + Space or click start.";
  }
}

function escapeHtml(s) {
  return String(s || "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
}

async function toggleDictation() {
  try {
    await invoke("dictation_toggle");
  } catch (e) {
    setDictationState("error", String(e));
    toast(String(e), true);
  }
}

function bindNav() {
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".nav-item").forEach((b) => b.classList.toggle("active", b === btn));
      document.querySelectorAll(".page").forEach((p) => p.classList.toggle("active", p.id === "page-" + btn.dataset.page));
      document.querySelector(".main").scrollTop = 0;
    });
  });
  $("seeAllHistory").onclick = () => document.querySelector('.nav-item[data-page="history"]').click();
  $("openSettingsBtn").onclick = () => document.querySelector('.nav-item[data-page="settings"]').click();
}

function bindSettings() {
  document.querySelectorAll("#polishSegmented .segment").forEach((b) => {
    b.onclick = () => {
      document.querySelectorAll("#polishSegmented .segment").forEach((x) => x.classList.toggle("active", x === b));
    };
  });
  $("toggleKeyBtn").onclick = () => {
    const input = $("apiKey");
    input.type = input.type === "password" ? "text" : "password";
    $("toggleKeyBtn").textContent = input.type === "password" ? "Show" : "Hide";
  };
  $("toggleAiKeyBtn").onclick = () => {
    const input = $("aiApiKey");
    input.type = input.type === "password" ? "text" : "password";
    $("toggleAiKeyBtn").textContent = input.type === "password" ? "Show" : "Hide";
  };
  $("saveSettingsBtn").onclick = async () => {
    const activeStyle = document.querySelector("#polishSegmented .segment.active");
    const next = {
      ...state.settings,
      api_key: $("apiKey").value.trim(),
      model: $("model").value,
      language: $("language").value,
      polish_style: activeStyle ? activeStyle.dataset.style : "light",
      mic_device: $("micDevice").value,
      context_awareness: $("contextAwareness").checked,
      ai_base_url: $("aiBaseUrl").value.trim(),
      ai_api_key: $("aiApiKey").value.trim(),
      ai_model: $("aiModel").value.trim(),
      ai_system_prompt: $("aiSystemPrompt").value.trim(),
    };
    try {
      state.settings = await invoke("save_settings", { settings: next });
      applySettings();
      toast("Settings saved");
    } catch (e) {
      toast(String(e), true);
    }
  };
}

function bindDictionary() {
  const add = async () => {
    const text = $("dictText").value.trim();
    const description = $("dictDesc").value.trim();
    if (!text) return toast("Keyword cannot be empty", true);
    try {
      await invoke("add_dictionary", { text, description });
      $("dictText").value = "";
      $("dictDesc").value = "";
      await reloadData();
      toast("Keyword added");
    } catch (e) {
      toast(String(e), true);
    }
  };
  $("addDictBtn").onclick = add;
  $("dictText").addEventListener("keydown", (e) => { if (e.key === "Enter") add(); });
}

function bindHistory() {
  $("clearHistoryBtn").onclick = async () => {
    if (!confirm("Clear all dictation history on this device?")) return;
    try {
      await invoke("clear_history");
      await reloadData();
      toast("History cleared");
    } catch (e) {
      toast(String(e), true);
    }
  };
}

function bindSetupModal() {
  const modal = $("setupModal");
  $("setupSaveBtn").onclick = async () => {
    const key = $("setupKey").value.trim();
    if (!key) return toast("Paste your Deepgram API key first", true);
    try {
      state.settings = await invoke("save_settings", { settings: { ...state.settings, api_key: key } });
      applySettings();
      modal.classList.remove("open");
      toast("Deepgram connected");
    } catch (e) {
      toast(String(e), true);
    }
  };
  $("setupLaterBtn").onclick = () => modal.classList.remove("open");
  $("setupKey").addEventListener("keydown", (e) => { if (e.key === "Enter") $("setupSaveBtn").click(); });
}

async function bindEvents() {
  await listen("dictation://state", (event) => {
    const p = event.payload || {};
    setDictationState(p.state || "idle", p.message || "");
    if (p.state === "error" && p.message) toast(p.message, true);
  });
  await listen("dictation://partial", (event) => {
    const text = event.payload?.text || "";
    $("livePreview").textContent = text ? `“${text}”` : "";
  });
  await listen("dictation://result", async (event) => {
    const p = event.payload || {};
    $("livePreview").textContent = p.text ? `Inserted: “${p.text}”` : "";
    if (p.polish_style === "ai" && p.polished_by !== "ai") {
      toast("AI polish unavailable — used local Polished style", true);
    } else if (p.inserted) {
      toast(p.method === "paste" ? "Inserted at cursor" : "Copied to clipboard — press Ctrl+V to paste");
    } else if (p.error) {
      toast("Insertion unavailable: " + p.error, true);
    }
    await reloadData();
  });
}

async function init() {
  bindNav();
  bindSettings();
  bindDictionary();
  bindHistory();
  bindSetupModal();
  await bindEvents();
  try {
    await reloadData();
    await loadMics();
    const configured = await invoke("api_key_configured");
    if (!configured) $("setupModal").classList.add("open");
  } catch (e) {
    toast("Failed to load local data: " + e, true);
  }
  $("toggleBtn").onclick = toggleDictation;
}

init();
