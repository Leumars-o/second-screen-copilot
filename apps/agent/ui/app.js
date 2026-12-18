// @ts-check
// Settings window. Plain ES module, no build step: every action is a Tauri command in
// src/app.rs. Secrets are write-only from here (the page only learns whether a key is set).

/** @type {(cmd: string, args?: Record<string, unknown>) => Promise<any>} */
// @ts-ignore - injected by Tauri (app.withGlobalTauri)
const invoke = window.__TAURI__.core.invoke;

const $ = (/** @type {string} */ s) => /** @type {HTMLElement} */ (document.querySelector(s));
/** @param {string} sel */
const form = (sel) => /** @type {HTMLFormElement} */ (document.querySelector(sel));

/** @type {any} */
let state = null;
/** @type {any[]} */
let profiles = [];

function showError(/** @type {unknown} */ e) {
  const b = $("#error");
  b.textContent = e ? String(e) : "";
  b.hidden = !e;
}

/** Run a command, show its error in the banner. */
async function call(/** @type {string} */ cmd, /** @type {Record<string, unknown>} */ args = {}) {
  try {
    const r = await invoke(cmd, args);
    showError(null);
    return r;
  } catch (e) {
    showError(e);
    throw e;
  }
}

function setField(/** @type {HTMLFormElement} */ f, /** @type {string} */ name, /** @type {any} */ v) {
  const el = /** @type {HTMLInputElement} */ (f.elements.namedItem(name));
  if (!el) return;
  if (el.type === "checkbox") el.checked = !!v;
  else el.value = v ?? "";
}
function getField(/** @type {HTMLFormElement} */ f, /** @type {string} */ name) {
  const el = /** @type {HTMLInputElement} */ (f.elements.namedItem(name));
  return el.type === "checkbox" ? el.checked : el.value;
}

/** Was the agent running at the last state poll? Data sections load when it comes up. */
let wasRunning = false;

async function refreshState() {
  state = await invoke("get_state");
  // The page can load before the agent is up (slow start, a Keychain prompt, a restart after
  // saving settings). Profiles, instructions and About me need it running, so load them the
  // moment it is; otherwise they stay empty until the window is reopened.
  if (state.running && !wasRunning) loadData().catch(showError);
  wasRunning = state.running;
  const st = $("#status");
  st.textContent = !state.running ? "not running" : state.capturing ? "capturing" : `ready · ${state.config.mode}`;
  st.className = "pill" + (state.capturing ? " on" : "");
  $("#version").textContent = state.version;
  if (state.error) showError(`Agent failed to start: ${state.error}`);
  $("#capture").textContent = state.capturing ? "Stop capture" : "Start capture";
  $("#capture-info").textContent = state.running
    ? `Speech-to-text: ${state.stt || "none"} · screen reader: ${state.screen_available ? "on" : "unavailable"}`
    : "";
  const h = state.config.hotkeys;
  $("#hotkeys").textContent = `Hotkeys: capture ${h.capture_toggle} · answer now ${h.answer_now} · answer from screen ${h.screen_answer} · save screen as instruction ${h.screen_instruction} · add screen to stack ${h.screen_stack_add} · overlay ${h.overlay_toggle} · prompter ${h.prompter_play} · hide tray ${h.tray_toggle}`;
  $("#overlay-hotkey").textContent = `${h.overlay_toggle} shows or hides it.`;
  renderOverlayStatus();
  $("#pr-hotkey").textContent = h.prompter_play;
  $("#pr-keys").textContent = `While it's open: ${h.prompter_play} play/pause, ${h.prompter_back} / ${h.prompter_forward} back/forward, ${h.prompter_slower} / ${h.prompter_faster} slower/faster.`;
  $("#instr-hotkey").textContent = `${h.screen_instruction} saves the focused window as an instruction and turns it on.`;
  $("#phone-info").textContent = state.phone ? `Paired: ${state.phone} — ${state.link ?? ""}` : "No phone paired.";
  $("#lan-tls").textContent = lanTlsText(state.lan_tls);
  const dl = $("#download");
  dl.textContent = state.download ?? "";
  dl.hidden = !state.download;
  /** @type {HTMLButtonElement} */ ($("#unpair")).disabled = !state.phone;
  $("#testing-row").hidden = !state.debug_build;
}

/** LanTlsStatus from ssc-transport: {state: off|starting|active|failed, ...}. */
function lanTlsText(/** @type {any} */ t) {
  if (!t || t.state === "off") return "LAN: plain ws:// (set a LAN domain + Cloudflare token for wss://)";
  if (t.state === "starting") return "LAN TLS: setting up DNS and certificate… (pairing waits for it)";
  if (t.state === "active") {
    const until = new Date(t.not_after * 1000).toLocaleDateString();
    return `LAN TLS: wss://${t.domain}${t.ip ? ` → ${t.ip}` : ""} · certificate until ${until}${t.warning ? ` · warning: ${t.warning}` : ""}`;
  }
  return `LAN TLS failed at ${t.stage}: ${t.message} (using ws:// LAN + relay)`;
}

function renderSettings() {
  const f = form("#settings");
  const c = state.config;
  for (const k of ["mode", "redaction", "redact_emails", "keep_transcripts", "screen_watch", "listen_mic", "relay_url", "lan_domain", "pwa_url", "lan_port", "testing"]) {
    setField(f, k, c[k]);
  }
  for (const k of ["gemini_tier", "strong_model", "strong_base_url", "decision_cloud_base_url"]) setField(f, k, c.models[k]);
}

// ---------- CR-26: display ----------

const SELFTEST_TEXT = /** @type {Record<string, string>} */ ({
  pending: "not checked yet (runs the first time the overlay is shown)",
  running: "checking…",
  hidden: "hidden from screen capture on this Mac ✓",
  visible: "VISIBLE to screen capture on this Mac, so answers stay on the phone",
});

function renderOverlayStatus() {
  const o = state.overlay;
  /** @type {HTMLButtonElement} */ ($("#overlay-toggle")).textContent = o.visible ? "Hide overlay" : "Show overlay";
  const test = o.selftest.state === "unknown" ? `couldn't check (${o.selftest.detail}), so answers stay on the phone` : SELFTEST_TEXT[o.selftest.state];
  const target = state.config.overlay.answers_to;
  const live = o.live ? "showing answers" : target === "phone" ? "not used for answers" : "not showing answers (they go to the phone)";
  $("#overlay-status").textContent = `Overlay: ${o.visible ? "on screen" : "hidden"} · ${live} · capture check: ${test}`;
}

function renderDisplay() {
  const f = form("#display");
  for (const k of ["answers_to", "opacity", "width", "height", "font_size"]) setField(f, k, state.config.overlay[k]);
}

/** Applied live (no restart), so switching mid-call keeps the call going. */
async function saveDisplay(/** @type {boolean} */ resetPosition = false) {
  const f = form("#display");
  const o = structuredClone(state.config.overlay);
  o.answers_to = getField(f, "answers_to");
  for (const k of ["opacity", "width", "height", "font_size"]) o[k] = Number(getField(f, k));
  if (resetPosition) o.position = null;
  await call("set_overlay", { overlay: o });
  await refreshState();
  renderDisplay();
}

function renderKeys() {
  const box = $("#keys");
  box.replaceChildren();
  for (const k of state.keys) {
    const row = document.createElement("div");
    row.className = "row";
    const label = document.createElement("label");
    label.textContent = `${k.label} ${k.set ? "(set)" : "(not set)"}`;
    const input = document.createElement("input");
    input.type = "password";
    input.autocomplete = "off";
    input.placeholder = k.set ? "•••••• (enter a new value to replace)" : "paste key";
    label.append(input);
    const save = document.createElement("button");
    save.textContent = "Save";
    save.onclick = async () => {
      await call("set_secret", { name: k.name, value: input.value });
      input.value = "";
      await refreshAll();
    };
    row.append(label, save);
    box.append(row);
  }
}

async function renderChecklist() {
  const items = await invoke("permission_checklist");
  const ul = $("#checklist");
  ul.replaceChildren();
  for (const p of items) {
    const li = document.createElement("li");
    const s = document.createElement("span");
    s.className = `state ${p.status}`;
    s.textContent = p.status === "granted" ? "✓ granted" : p.status === "missing" ? "missing" : "check";
    const text = document.createElement("span");
    text.innerHTML = "";
    const b = document.createElement("b");
    b.textContent = p.name;
    text.append(b, document.createTextNode(` — ${p.why}`));
    text.style.flex = "1";
    li.append(s, text);
    if (p.status !== "granted") {
      const btn = document.createElement("button");
      btn.className = "secondary";
      btn.textContent = "Grant";
      btn.onclick = () => call("request_permission", { id: p.id }).then(() => renderChecklist());
      li.append(btn);
    }
    ul.append(li);
  }
}

async function renderProfiles() {
  if (!state?.running) return;
  profiles = await invoke("list_profiles");
  for (const sel of [/** @type {HTMLSelectElement} */ ($("#profile-pick")), /** @type {HTMLSelectElement} */ ($("#session-profile"))]) {
    const cur = sel.value;
    sel.replaceChildren(...profiles.map((p) => new Option(p.name, p.id)));
    if (profiles.some((p) => p.id === cur)) sel.value = cur;
  }
  await showProfile();
}

async function showProfile() {
  const id = /** @type {HTMLSelectElement} */ ($("#profile-pick")).value;
  const p = profiles.find((x) => x.id === id) ?? { id: "", name: "", instructions: "" };
  const f = form("#profile");
  for (const k of ["id", "name", "instructions"]) setField(f, k, p[k]);
  const ul = $("#docs");
  ul.replaceChildren();
  if (!id) return;
  for (const d of await invoke("list_docs", { profile: id })) {
    const li = document.createElement("li");
    const t = document.createElement("span");
    t.style.flex = "1";
    t.textContent = `${d.name} · ${d.chunks} chunks`;
    const del = document.createElement("button");
    del.className = "danger";
    del.textContent = "Delete";
    del.onclick = async () => {
      await call("delete_doc", { id: d.id });
      await showProfile();
    };
    li.append(t, del);
    ul.append(li);
  }
}

// ---------- CR-24: instructions ----------

const KIND_LABEL = /** @type {Record<string, string>} */ ({ text: "typed", file: "file", screen: "screenshot" });
/** Instruction being edited (the list is not re-rendered under it). */
let editingInstruction = /** @type {string | null} */ (null);
let lastInstructions = "";

async function renderInstructions(force = false) {
  if (!state?.running) return;
  if (editingInstruction && !force) return;
  const list = await invoke("list_instructions");
  const key = JSON.stringify(list);
  if (!force && key === lastInstructions) return;
  lastInstructions = key;
  const ul = $("#instructions");
  if (!list.length) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = "No instructions yet.";
    ul.replaceChildren(li);
    return;
  }
  ul.replaceChildren(...list.map((/** @type {any} */ i) => instructionRow(i)));
}

function instructionRow(/** @type {any} */ i) {
  const li = document.createElement("li");
  li.className = "instr";
  if (i.thumb) {
    const img = document.createElement("img");
    img.src = i.thumb; // data: URL built by the agent from the stored thumbnail
    img.alt = "Screenshot";
    li.append(img);
  }
  const text = document.createElement("div");
  text.className = "text";
  const title = document.createElement("strong");
  title.textContent = i.title;
  const meta = document.createElement("span");
  meta.className = "muted";
  meta.textContent = `${KIND_LABEL[i.kind] ?? i.kind}${i.active ? " · on" : ""}`;
  const preview = document.createElement("span");
  preview.className = "preview";
  preview.textContent = i.body;
  text.append(title, meta, preview);

  const on = document.createElement("label");
  on.className = "check";
  const box = document.createElement("input");
  box.type = "checkbox";
  box.checked = i.active;
  box.onchange = async () => {
    await call("set_instruction_active", { id: i.id, active: box.checked }).catch(() => {});
    await renderInstructions(true);
  };
  on.append(box, " On");

  const edit = document.createElement("button");
  edit.className = "secondary";
  edit.textContent = "Edit";
  edit.onclick = () => {
    editingInstruction = i.id;
    const box = document.createElement("div");
    box.className = "edit";
    const t = document.createElement("input");
    t.value = i.title;
    t.maxLength = 200;
    const b = document.createElement("textarea");
    b.value = i.body;
    b.rows = 4;
    b.maxLength = 8000;
    const row = document.createElement("div");
    row.className = "row";
    const save = document.createElement("button");
    save.textContent = "Save";
    save.onclick = async () => {
      await call("update_instruction", { id: i.id, title: t.value, body: b.value }).catch(() => {});
      editingInstruction = null;
      await renderInstructions(true);
    };
    const cancel = document.createElement("button");
    cancel.className = "secondary";
    cancel.textContent = "Cancel";
    cancel.onclick = async () => {
      editingInstruction = null;
      await renderInstructions(true);
    };
    row.append(save, cancel);
    box.append(t, b, row);
    li.replaceChildren(box);
  };

  const del = document.createElement("button");
  del.className = "danger";
  del.textContent = "Delete";
  del.onclick = async () => {
    if (!confirm(`Delete "${i.title}"?`)) return;
    await call("delete_instruction", { id: i.id }).catch(() => {});
    await renderInstructions(true);
  };
  li.append(text, on, edit, del);
  return li;
}

// ---------- CR-28: teleprompter scripts ----------

const SOURCE_LABEL = /** @type {Record<string, string>} */ ({ typed: "typed", file: "document", media: "transcribed" });
let editingScript = /** @type {string | null} */ (null);

/** Minutes at a speaking pace of 140 words a minute. */
const readTime = (/** @type {number} */ words) => `${Math.max(1, Math.round(words / 140))} min`;

async function renderScripts(force = false) {
  if (!state?.running) return;
  if (editingScript && !force) return;
  const list = await invoke("list_scripts");
  const ul = $("#scripts");
  if (!list.length) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = "No scripts yet.";
    ul.replaceChildren(li);
    return;
  }
  ul.replaceChildren(...list.map((/** @type {any} */ s) => scriptRow(s)));
}

function scriptRow(/** @type {any} */ s) {
  const li = document.createElement("li");
  li.className = "instr";
  const text = document.createElement("div");
  text.className = "text";
  const title = document.createElement("strong");
  title.textContent = s.title;
  const meta = document.createElement("span");
  meta.className = "muted";
  const from = s.source_name ? ` · ${s.source_name}` : "";
  meta.textContent = `${SOURCE_LABEL[s.source] ?? s.source}${from} · ${s.words} words · ~${readTime(s.words)}${s.styled ? " · styled" : ""}`;
  text.append(title, meta);

  const open = document.createElement("button");
  open.textContent = "Open in overlay";
  open.onclick = () => call("prompter_open", { id: s.id }).catch(() => {});

  const edit = document.createElement("button");
  edit.className = "secondary";
  edit.textContent = "Edit";
  edit.onclick = async () => {
    const full = await call("get_script", { id: s.id }).catch(() => null);
    if (!full) return;
    editingScript = s.id;
    const box = document.createElement("div");
    box.className = "edit";
    const t = document.createElement("input");
    t.value = full.title;
    t.maxLength = 200;
    const b = document.createElement("textarea");
    b.value = full.body;
    b.rows = 14;
    const note = document.createElement("span");
    note.className = "muted small";
    note.textContent = full.rich ? "Saving an edit keeps the text only: the document's styling is dropped. Import the file again to get it back." : "";
    const row = document.createElement("div");
    row.className = "row";
    const save = document.createElement("button");
    save.textContent = "Save";
    save.onclick = async () => {
      await call("update_script", { id: s.id, title: t.value, body: b.value }).catch(() => {});
      editingScript = null;
      await renderScripts(true);
    };
    const cancel = document.createElement("button");
    cancel.className = "secondary";
    cancel.textContent = "Cancel";
    cancel.onclick = async () => {
      editingScript = null;
      await renderScripts(true);
    };
    row.append(save, cancel);
    box.append(t, b, note, row);
    li.replaceChildren(box);
  };

  const styles = document.createElement("button");
  styles.className = "secondary";
  styles.textContent = "Styles";
  styles.hidden = !s.styled;
  styles.onclick = () => showStyles(li, s);

  const del = document.createElement("button");
  del.className = "danger";
  del.textContent = "Delete";
  del.onclick = async () => {
    if (!confirm(`Delete "${s.title}"?`)) return;
    await call("delete_script", { id: s.id }).catch(() => {});
    await renderScripts(true);
  };
  li.append(text, open, styles, edit, del);
  return li;
}

const HEX = /^#[0-9a-f]{6}$/i;

/** CR-29: the styles found in a styled script; the user ticks the ones read aloud. */
async function showStyles(/** @type {HTMLElement} */ li, /** @type {any} */ s) {
  const full = await call("get_script", { id: s.id }).catch(() => null);
  if (!full?.rich) return;
  editingScript = s.id;
  const box = document.createElement("div");
  box.className = "edit";
  const head = document.createElement("span");
  head.className = "muted small";
  head.textContent = "Tick the styles you read aloud. The others (directions, labels, headings) stay on screen, dimmed, and voice-follow won't listen for them.";
  box.append(head);
  const spoken = new Set(full.spoken);
  /** @type {HTMLInputElement[]} */
  const boxes = [];
  full.rich.styles.forEach((/** @type {any} */ st, /** @type {number} */ i) => {
    const row = document.createElement("label");
    row.className = "check style-row";
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = spoken.has(i);
    cb.dataset.i = String(i);
    boxes.push(cb);
    const sw = document.createElement("span");
    sw.className = "swatch";
    if (typeof st.color === "string" && HEX.test(st.color)) sw.style.background = st.color;
    const sample = document.createElement("span");
    sample.className = "sample";
    sample.textContent = st.sample || "…";
    if (st.bold) sample.style.fontWeight = "700";
    if (st.italic) sample.style.fontStyle = "italic";
    if (st.mono) sample.style.fontFamily = "ui-monospace, Menlo, monospace";
    const meta = document.createElement("span");
    meta.className = "muted small";
    const kind = [st.bold && "bold", st.italic && "italic", st.mono && "mono"].filter(Boolean).join(" ") || "regular";
    meta.textContent = `${st.font} ${kind} ${st.size} pt · ${st.words} words`;
    row.append(cb, sw, sample, meta);
    box.append(row);
  });
  const row = document.createElement("div");
  row.className = "row";
  const save = document.createElement("button");
  save.textContent = "Save";
  save.onclick = async () => {
    const styles = boxes.filter((b) => b.checked).map((b) => Number(b.dataset.i));
    await call("set_script_spoken", { id: s.id, styles }).catch(() => {});
    editingScript = null;
    await renderScripts(true);
  };
  const cancel = document.createElement("button");
  cancel.className = "secondary";
  cancel.textContent = "Cancel";
  cancel.onclick = async () => {
    editingScript = null;
    await renderScripts(true);
  };
  row.append(save, cancel);
  box.append(row);
  li.replaceChildren(box);
}

async function renderAbout() {
  if (!state?.running) return;
  const a = await invoke("get_about_me");
  const f = form("#about");
  for (const k of ["name", "role", "company", "product", "tone", "preferred_answers"]) setField(f, k, a?.[k]);
}

async function refreshDebug() {
  const rows = await invoke("debug_stats");
  const body = /** @type {HTMLElement} */ ($("#debug tbody"));
  body.replaceChildren(
    ...rows.map((/** @type {any} */ r) => {
      const tr = document.createElement("tr");
      for (const v of [r.from, r.to, r.count, r.p50_ms ?? "–", r.p95_ms ?? "–"]) {
        const td = document.createElement("td");
        td.textContent = String(v);
        tr.append(td);
      }
      return tr;
    }),
  );
}

async function refreshAll() {
  await refreshState();
  renderSettings();
  renderDisplay();
  renderKeys();
  await renderChecklist();
  await loadData();
}

/** Sections read from the agent's memory; each is a no-op while the agent isn't running. */
async function loadData() {
  await renderProfiles();
  await renderInstructions(true);
  await renderScripts(true);
  await renderAbout();
}

// ---------- actions ----------

$("#capture").onclick = async () => {
  await call("toggle_capture", { profile: /** @type {HTMLSelectElement} */ ($("#session-profile")).value || null });
  await refreshState();
};
$("#answer").onclick = () => call("answer_now");
$("#pair").onclick = async () => {
  const svg = await call("begin_pairing");
  const box = $("#qr");
  box.innerHTML = svg; // generated by ssc-crypto from the QR payload, not user content
  box.hidden = false;
  setTimeout(() => (box.hidden = true), 120_000); // the offer expires after 120 s
};
$("#unpair").onclick = async () => {
  if (!confirm("Unpair the phone? It will need to scan a new QR code.")) return;
  await call("unpair");
  await refreshState();
};
form("#about").onsubmit = async (e) => {
  e.preventDefault();
  const f = form("#about");
  const about = Object.fromEntries(["name", "role", "company", "product", "tone", "preferred_answers"].map((k) => [k, getField(f, k)]));
  await call("set_about_me", { about });
};
$("#profile-pick").onchange = showProfile;
$("#profile-new").onclick = () => {
  /** @type {HTMLSelectElement} */ ($("#profile-pick")).value = "";
  const f = form("#profile");
  for (const k of ["id", "name", "instructions"]) setField(f, k, "");
  $("#docs").replaceChildren();
};
form("#profile").onsubmit = async (e) => {
  e.preventDefault();
  const f = form("#profile");
  const profile = { id: getField(f, "id"), name: getField(f, "name"), instructions: getField(f, "instructions") };
  await call("put_profile", { profile });
  await renderProfiles();
  /** @type {HTMLSelectElement} */ ($("#profile-pick")).value = String(profile.id);
  await showProfile();
};
$("#doc-file").onchange = async (e) => {
  const input = /** @type {HTMLInputElement} */ (e.target);
  const profile = /** @type {HTMLSelectElement} */ ($("#profile-pick")).value;
  if (!profile) return showError("Save or pick a profile first.");
  for (const file of Array.from(input.files ?? [])) {
    $("#doc-status").textContent = `Indexing ${file.name}…`;
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    const n = await call("upload_doc", { profile, name: file.name, bytes }).catch(() => null);
    $("#doc-status").textContent = n === null ? "" : `${file.name}: ${n} chunks`;
  }
  input.value = "";
  await showProfile();
};
form("#instr-add").onsubmit = async (e) => {
  e.preventDefault();
  const f = form("#instr-add");
  const text = String(getField(f, "text")).trim();
  if (!text) return;
  await call("add_instruction_text", { title: String(getField(f, "title")).trim() || null, text });
  f.reset();
  await renderInstructions(true);
};
$("#instr-file").onchange = async (e) => {
  const input = /** @type {HTMLInputElement} */ (e.target);
  for (const file of Array.from(input.files ?? [])) {
    $("#instr-status").textContent = `Reading ${file.name}…`;
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    const ok = await call("add_instruction_file", { name: file.name, bytes }).then(() => true, () => false);
    $("#instr-status").textContent = ok ? `${file.name}: added and on` : "";
  }
  input.value = "";
  await renderInstructions(true);
};
form("#script-add").onsubmit = async (e) => {
  e.preventDefault();
  const f = form("#script-add");
  const text = String(getField(f, "text")).trim();
  if (!text) return;
  await call("add_script_text", { title: String(getField(f, "title")).trim() || null, text });
  f.reset();
  await renderScripts(true);
};
$("#script-file").onchange = async (e) => {
  const input = /** @type {HTMLInputElement} */ (e.target);
  for (const file of Array.from(input.files ?? [])) {
    $("#script-status").textContent = `Reading ${file.name}…`;
    const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
    const s = await call("add_script_file", { name: file.name, bytes }).catch(() => null);
    $("#script-status").textContent = s ? `${file.name}: ${s.words} words` : "";
  }
  input.value = "";
  await renderScripts(true);
};
const mediaBtn = /** @type {HTMLButtonElement} */ ($("#script-media"));
mediaBtn.onclick = async () => {
  mediaBtn.disabled = true;
  try {
    const s = await call("import_script_media").catch(() => null);
    $("#script-status").textContent = s ? `${s.source_name}: ${s.words} words transcribed` : "";
  } finally {
    mediaBtn.disabled = false;
  }
  await renderScripts(true);
};
// @ts-ignore - injected by Tauri (app.withGlobalTauri)
window.__TAURI__.event.listen("script:progress", (/** @type {any} */ e) => {
  const { name, pct } = e.payload;
  $("#script-status").textContent = pct >= 100 ? `${name}: saving…` : `Transcribing ${name}… ${pct}%`;
});
form("#display").onchange = () => saveDisplay().catch(() => {});
form("#display").onsubmit = (e) => e.preventDefault();
$("#overlay-toggle").onclick = async () => {
  await call("toggle_overlay");
  await refreshState();
};
$("#overlay-reset").onclick = () => saveDisplay(true).catch(() => {});
form("#settings").onsubmit = async (e) => {
  e.preventDefault();
  const f = form("#settings");
  const c = structuredClone(state.config);
  for (const k of ["mode", "redaction", "redact_emails", "keep_transcripts", "screen_watch", "listen_mic", "testing"]) c[k] = getField(f, k);
  for (const k of ["relay_url", "lan_domain", "pwa_url"]) c[k] = getField(f, k) || null;
  c.lan_port = Number(getField(f, "lan_port"));
  c.models.gemini_tier = getField(f, "gemini_tier");
  c.models.strong_model = getField(f, "strong_model") || null;
  c.models.strong_base_url = getField(f, "strong_base_url") || null;
  c.models.decision_cloud_base_url = getField(f, "decision_cloud_base_url");
  await call("save_config", { config: c });
  await refreshAll();
};

await refreshAll().catch(showError);
setInterval(() => refreshState().catch(() => {}), 2000);
setInterval(() => refreshDebug().catch(() => {}), 2000);
setInterval(() => renderChecklist().catch(() => {}), 5000);
// Instructions also change from the hotkey, the phone and the end of a session.
setInterval(() => renderInstructions().catch(() => {}), 2000);
