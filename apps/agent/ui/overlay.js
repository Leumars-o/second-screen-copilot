// @ts-check
// CR-26/27 overlay page: a compact control panel and answer view.
// In: overlay:msg (phone protocol messages mirrored by the agent: answers per the display target,
// plus agent.status, session.*, transcript.partial, instruction.list, screen.stack while the
// overlay is proven hidden from capture), overlay:style ({font_size, notice}), overlay:sync,
// overlay:prompter ({cmd: open|toggle|back|forward|slower|faster, id?}: prompter hotkeys and
// "Open in overlay" from Settings).
// Out: one command, overlay_action (allowlisted in src/overlay.rs). Rendering uses textContent
// only: answer text comes from a model and must never become markup.

// @ts-ignore - injected by Tauri (app.withGlobalTauri)
const { listen } = window.__TAURI__.event;
// @ts-ignore
const { invoke } = window.__TAURI__.core;

const MAX_CARDS = 20;
const $ = (/** @type {string} */ s) => /** @type {HTMLElement} */ (document.querySelector(s));
const input = /** @type {HTMLInputElement} */ ($("#ask-text"));
const profileSel = /** @type {HTMLSelectElement} */ ($("#profile"));

/** The one way out of this page. */
async function act(/** @type {Record<string, unknown>} */ action) {
  try {
    const snap = await invoke("overlay_action", { action });
    if (snap) render(snap);
    return snap;
  } catch (e) {
    flash(String(e));
    return null;
  }
}
const command = (/** @type {Record<string, unknown>} */ c) => act({ kind: "command", command: c });
/** A read-only request whose reply is data, not the controls snapshot. Throws the error text. */
async function query(/** @type {Record<string, unknown>} */ action) {
  return await invoke("overlay_action", { action });
}

function el(/** @type {string} */ tag, /** @type {string} */ cls = "", /** @type {string} */ text = "") {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  e.textContent = text;
  return e;
}
function button(/** @type {string} */ text, /** @type {() => void} */ onClick, /** @type {string} */ cls = "") {
  const b = /** @type {HTMLButtonElement} */ (el("button", cls, text));
  b.type = "button";
  b.onclick = onClick;
  return b;
}

let noticeTimer = 0;
let styleNotice = "";
let dismissed = "";
function flash(/** @type {string} */ text) {
  $("#notice-text").textContent = text;
  $("#notice").hidden = false;
  clearTimeout(noticeTimer);
  noticeTimer = window.setTimeout(() => showNotice(styleNotice), 4000);
}
/** The standing notice; once dismissed it stays away until its text changes. */
function showNotice(/** @type {string} */ text) {
  $("#notice-text").textContent = text;
  $("#notice").hidden = !text || text === dismissed;
}
$("#notice-x").onclick = () => {
  dismissed = $("#notice-text").textContent || "";
  $("#notice").hidden = true;
};

// ---------- controls state ----------

/** @type {any} */
let snap = null;
let capturing = false;

function render(/** @type {any} */ s) {
  snap = s;
  capturing = s.capturing;
  const cur = profileSel.value;
  profileSel.replaceChildren(...s.profiles.map((/** @type {any} */ p) => new Option(p.name, p.id)));
  if (s.profiles.some((/** @type {any} */ p) => p.id === cur)) profileSel.value = cur;
  profileSel.hidden = s.profiles.length === 0;
  renderListen();
  document.body.classList.toggle("collapsed", s.collapsed);
  $("#collapse").textContent = s.collapsed ? "+" : "–";
  document.documentElement.style.setProperty("--fs", `${s.font_size}px`);
  for (const b of document.querySelectorAll(".size")) b.classList.toggle("active", /** @type {HTMLElement} */ (b).dataset.size === s.size);
  /** @type {HTMLInputElement} */ ($("#opacity")).value = String(s.opacity);
  /** @type {HTMLInputElement} */ ($("#show-mine")).checked = s.show_my_transcript;
  if (showMine !== s.show_my_transcript) {
    showMine = s.show_my_transcript;
    renderTranscript();
  }
  styleNotice = s.notice || (s.answers_to === "phone" ? "Answers go to your phone. Settings → Display → Overlay to show them here." : "");
  showNotice(styleNotice);
  if (!s.running) setStatus("", "agent starting…");
}

function renderListen() {
  const b = $("#listen");
  /** @type {HTMLElement} */ (b.querySelector(".l")).textContent = capturing ? "Stop" : "Listen";
  b.classList.toggle("on", capturing);
  profileSel.disabled = capturing;
}

function badge(/** @type {string} */ sel, /** @type {number} */ n) {
  const b = $(sel);
  b.textContent = String(n);
  b.hidden = n === 0;
}

function setStatus(/** @type {string} */ health, /** @type {string} */ text) {
  $("#dot").className = "dot " + (capturing ? "rec" : health);
  $("#status").textContent = text;
  $("#status").title = text;
}

// ---------- answers ----------

/** @type {Map<string, {el: HTMLElement, cue: string, detail: string, done: boolean}>} */
const answers = new Map();
/** The card the ask box follows up on, if the user picked one. */
let replyTo = /** @type {string | null} */ (null);

function start(/** @type {any} */ p) {
  if (answers.has(p.answer_id)) return;
  showView("answers");
  const list = $("#answers");
  for (const c of list.querySelectorAll(".card")) c.classList.add("old");
  const card = el("div", "card");
  const model = String(p.model || "").split("/").pop();
  const meta = el("div", "meta");
  meta.append(el("span", "", `${p.format}${p.shots ? ` · ${p.shots} captures` : ""} · ${model}`), el("span", "live", "●"));
  card.append(meta, el("div", "cue"), el("div", "detail"));
  list.prepend(card);
  answers.set(p.answer_id, { el: card, cue: "", detail: "", done: false });
  const cards = list.querySelectorAll(".card");
  for (let i = MAX_CARDS; i < cards.length; i++) {
    for (const [id, a] of answers) if (a.el === cards[i]) answers.delete(id);
    cards[i].remove();
  }
  list.scrollTop = 0;
  $("#empty").hidden = true;
}

function delta(/** @type {any} */ p) {
  const a = answers.get(p.answer_id);
  if (!a || a.done) return;
  if (p.block === "detail") a.detail += p.text;
  else a.cue += p.text;
  /** @type {HTMLElement} */ (a.el.querySelector(".cue")).textContent = a.cue;
  /** @type {HTMLElement} */ (a.el.querySelector(".detail")).textContent = a.detail;
}

function end(/** @type {any} */ p) {
  const a = answers.get(p.answer_id);
  if (!a) return;
  a.done = true;
  a.el.querySelector(".live")?.remove();
  const id = p.answer_id;
  if (p.reason !== "done") {
    a.el.append(el("div", "fail", p.reason === "cancelled" ? "Cancelled" : "The answer failed (details in the logs)."));
  }
  const cue = /** @type {HTMLElement} */ (a.el.querySelector(".cue"));
  if (Array.isArray(p.cues) && p.cues.length > 0) {
    const ul = el("ul", "cues");
    for (const c of p.cues) {
      const li = el("li", c.expand ? "has-more" : "", c.text);
      if (c.expand) {
        li.onclick = () => {
          const open = li.querySelector(".more");
          if (open) open.remove();
          else li.append(el("div", "more", c.expand));
        };
      }
      ul.append(li);
    }
    cue.replaceChildren(ul);
  }
  if (p.fact) a.el.append(el("div", "fact", p.fact));
  if (p.reason !== "done") return;
  const row = el("div", "actions");
  const pin = button("Pin", () => { pin.classList.toggle("on"); command({ action: "pin", answer_id: id }); });
  const up = button("👍", () => rate(id, "up", up, down));
  const down = button("👎", () => rate(id, "down", down, up));
  row.append(
    button("Again", () => command({ action: "regenerate", answer_id: id })),
    button("Shorter", () => command({ action: "shorter", answer_id: id })),
    button("Number", () => command({ action: "number", answer_id: id })),
    button("Follow up", () => followUpOn(id)),
  );
  if (p.cues?.some((/** @type {any} */ c) => c.expand)) row.append(button("Expand", () => command({ action: "expand_all", answer_id: id })));
  row.append(pin, up, down);
  a.el.append(row);
}

function rate(/** @type {string} */ id, /** @type {string} */ value, /** @type {HTMLElement} */ on, /** @type {HTMLElement} */ off) {
  on.classList.add("on");
  off.classList.remove("on");
  command({ action: "feedback", answer_id: id, item: { kind: "rating", value } });
}

function followUpOn(/** @type {string} */ id) {
  replyTo = id;
  input.placeholder = "Follow up on this answer… (Esc cancels)";
  startTyping();
}

// ---------- stack and instructions (multi-part lists, merged like the phone does) ----------

/** @type {Record<string, {rev: number, parts: Map<number, any[]>}>} */
const pending = {};
function merge(/** @type {string} */ key, /** @type {any} */ p, /** @type {(items: any[]) => void} */ done) {
  let cur = pending[key];
  if (!cur || cur.rev !== p.rev || p.part === 0) cur = pending[key] = { rev: p.rev, parts: new Map() };
  cur.parts.set(p.part, p.items);
  if (cur.parts.size < p.parts) return;
  /** @type {any[]} */
  const items = [];
  for (let k = 0; k < p.parts; k++) items.push(...(cur.parts.get(k) ?? []));
  done(items);
}

function renderStack(/** @type {any[]} */ items, /** @type {any} */ p) {
  badge("#stack-n", items.length);
  const box = $("#stack-items");
  box.replaceChildren(
    ...items.map((it) => {
      const row = el("div", "row");
      row.append(el("span", "t", it.title || "Capture"), button("Remove", () => command({ action: "stack.remove", id: it.id }), "btn"));
      return row;
    }),
  );
  if (items.length === 0) box.append(el("div", "hint", `Empty. Add up to ${p.max} screens, then send them together.`));
  if (p.notice) flash(p.notice);
}

function renderNotes(/** @type {any[]} */ items, /** @type {any} */ p) {
  badge("#notes-n", items.filter((i) => i.active).length);
  const box = $("#notes-items");
  box.replaceChildren(
    ...items.map((it) => {
      const row = el("div", "row" + (it.active ? "" : " off"));
      const t = it.active ? "On" : "Off";
      row.append(el("span", "t", it.title), button(t, () => command({ action: "instruction.set_active", id: it.id, active: !it.active }), "btn" + (it.active ? " on" : "")));
      return row;
    }),
  );
  if (items.length === 0) box.append(el("div", "hint", "No instructions yet."));
  if (p.notice) flash(p.notice);
}

// ---------- transcript ----------

const MAX_LINES = 400;
/** Finished lines, oldest first. @type {{speaker: string, text: string}[]} */
const finals = [];
/** The line in progress per speaker. @type {Record<string, string>} */
const partial = { them: "", me: "" };
let showMine = true;

function line(/** @type {string} */ speaker, /** @type {string} */ text, /** @type {boolean} */ isPartial) {
  const d = el("div", `ln ${speaker}${isPartial ? " partial" : ""}`);
  d.append(el("b", "", speaker === "me" ? "You" : "Them"), document.createTextNode(text));
  return d;
}

function heardLine(/** @type {any} */ p) {
  const speaker = p.speaker === "me" ? "me" : "them";
  if (p.final) {
    finals.push({ speaker, text: p.text });
    if (finals.length > MAX_LINES) finals.shift();
    partial[speaker] = "";
  } else {
    partial[speaker] = p.text;
  }
  renderTranscript();
}

function renderTranscript() {
  const shown = finals.filter((f) => f.speaker === "them" || showMine);
  const live = ["them", "me"].filter((s) => partial[s] && (s === "them" || showMine));
  // Strip: the last two finished lines plus whatever is being said now.
  const strip = $("#heard");
  strip.replaceChildren(...shown.slice(-2).map((f) => line(f.speaker, f.text, false)), ...live.map((s) => line(s, partial[s], true)));
  strip.hidden = strip.childElementCount === 0 || view === "prompter";
  // Full view, newest at the bottom; stays pinned to the bottom unless scrolled up.
  const tx = $("#transcript");
  const atBottom = tx.scrollHeight - tx.scrollTop - tx.clientHeight < 30;
  $("#tx-items").replaceChildren(...shown.map((f) => line(f.speaker, f.text, false)), ...live.map((s) => line(s, partial[s], true)));
  $("#tx-hint").textContent = showMine ? "Them and you" : "Them only";
  if (atBottom) tx.scrollTop = tx.scrollHeight;
}

$("#heard").onclick = () => showView("transcript");
const showMineBox = /** @type {HTMLInputElement} */ ($("#show-mine"));
showMineBox.onchange = () => act({ kind: "show_mine", on: showMineBox.checked });

// ---------- views ----------

let view = "answers";
function showView(/** @type {string} */ name) {
  const was = view;
  view = name;
  for (const v of document.querySelectorAll(".view")) /** @type {HTMLElement} */ (v).hidden = v.id !== name;
  for (const b of document.querySelectorAll(".tab")) b.classList.toggle("active", /** @type {HTMLElement} */ (b).dataset.view === name);
  // Quick asks belong to answers; the ask box also carries the stack's question.
  $("#chips").hidden = name !== "answers";
  $("#ask").hidden = name !== "answers" && name !== "stack";
  input.placeholder = name === "stack" ? "Question for the stack (optional)…" : "Ask or follow up…";
  if ((was === "prompter") !== (name === "prompter")) {
    // The agent registers the prompter's arrow hotkeys only while it is on screen.
    act({ kind: "prompter", on: name === "prompter" });
    if (name === "prompter") prompterShown();
    else setPlaying(false);
  }
  renderTranscript();
}
for (const b of document.querySelectorAll(".tab")) {
  /** @type {HTMLElement} */ (b).onclick = () => {
    const name = /** @type {string} */ (/** @type {HTMLElement} */ (b).dataset.view);
    showView($(`#${name}`).hidden ? name : "answers");
  };
}
showView("answers");

// ---------- typing: the panel takes the keyboard only while the box is in use ----------

let typing = false;
function startTyping() {
  if (!typing) {
    typing = true;
    act({ kind: "keyboard", on: true });
  }
  input.focus();
}
function stopTyping() {
  if (!typing) return;
  typing = false;
  replyTo = null;
  input.placeholder = $("#stack").hidden ? "Ask or follow up…" : "Question for the stack (optional)…";
  input.blur();
  act({ kind: "keyboard", on: false });
}
input.addEventListener("mousedown", () => startTyping());
input.addEventListener("blur", () => stopTyping());
input.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    input.value = "";
    stopTyping();
  }
});
$("#ask").addEventListener("submit", (e) => {
  e.preventDefault();
  const text = input.value.trim();
  input.value = "";
  const onStack = !$("#stack").hidden;
  if (onStack) command({ action: "stack.send", ...(text ? { text } : {}) });
  else if (text) command({ action: "followup", text, ...(replyTo ? { answer_id: replyTo } : {}) });
  stopTyping();
});

// ---------- buttons ----------

$("#listen").onclick = () => act({ kind: "listen", profile: capturing ? null : profileSel.value || null });
$("#answer").onclick = () => {
  showView("answers");
  act({ kind: "answer_now" });
};
$("#screen").onclick = () => {
  showView("answers");
  command({ action: "screen" });
};
$("#stack-add").onclick = () => command({ action: "stack.add" });
$("#stack-clear").onclick = () => command({ action: "stack.clear" });
$("#stack-send").onclick = () => {
  const text = input.value.trim();
  input.value = "";
  command({ action: "stack.send", ...(text ? { text } : {}) });
};
$("#notes-screen").onclick = () => command({ action: "instruction.screen" });
$("#collapse").onclick = () => act({ kind: "collapse", on: !snap?.collapsed });
$("#hide").onclick = () => act({ kind: "hide" });
for (const c of document.querySelectorAll(".chip")) {
  /** @type {HTMLElement} */ (c).onclick = () => command({ action: "followup", text: /** @type {string} */ (/** @type {HTMLElement} */ (c).dataset.ask) });
}
for (const b of document.querySelectorAll(".size")) {
  /** @type {HTMLElement} */ (b).onclick = () => act({ kind: "size", size: /** @type {HTMLElement} */ (b).dataset.size });
}
const opacity = /** @type {HTMLInputElement} */ ($("#opacity"));
opacity.onchange = () => act({ kind: "opacity", opacity: Number(opacity.value) });

// ---------- events ----------

listen("overlay:msg", (/** @type {any} */ e) => {
  const m = e.payload;
  const p = m.payload;
  switch (m.type) {
    case "answer.start": return start(p);
    case "answer.delta": return delta(p);
    case "answer.end": return end(p);
    case "agent.status":
      capturing = p.capturing;
      renderListen();
      return setStatus(p.health, p.summary);
    case "session.start":
      capturing = true;
      finals.length = 0;
      partial.them = partial.me = "";
      renderTranscript();
      return renderListen();
    case "session.end":
      // The transcript stays up after the call; a new session clears it.
      capturing = false;
      partial.them = partial.me = "";
      renderTranscript();
      return renderListen();
    case "transcript.partial":
      return heardLine(p);
    case "screen.stack": return merge("stack", p, (items) => renderStack(items, p));
    case "instruction.list": return merge("notes", p, (items) => renderNotes(items, p));
  }
});

listen("overlay:style", (/** @type {any} */ e) => {
  document.documentElement.style.setProperty("--fs", `${e.payload.font_size}px`);
  styleNotice = e.payload.notice || styleNotice;
  showNotice(styleNotice);
  sync();
});

listen("overlay:sync", () => sync());

// ---------- CR-28 prompter ----------

const prScroll = $("#pr-scroll");
const prText = $("#pr-text");
const prSel = /** @type {HTMLSelectElement} */ ($("#pr-script"));
const MARK = 0.3; // reading line, fraction of the height
const store = {
  get: (/** @type {string} */ k, /** @type {number} */ d) => {
    const v = Number(localStorage.getItem(`pr.${k}`));
    return Number.isFinite(v) && v > 0 ? v : d;
  },
  set: (/** @type {string} */ k, /** @type {string | number} */ v) => localStorage.setItem(`pr.${k}`, String(v)),
};
let wpm = Math.min(300, Math.max(60, store.get("wpm", 140)));
let pfs = Math.min(64, Math.max(16, store.get("fs", 28)));
let scriptId = localStorage.getItem("pr.script") || "";
let words = 1;
let playing = false;
let pos = 0; // float scrollTop while playing (scrollTop alone loses sub-pixel steps)
let lastT = 0;

function prompterNote(/** @type {string} */ text) {
  const e = $("#pr-empty");
  e.textContent = text;
  e.hidden = !text;
}

/** Text padding so the first line starts on the reading line and the last can reach it. */
function layout() {
  const h = prScroll.clientHeight;
  const mark = Math.round(h * MARK);
  prText.style.paddingTop = `${mark}px`;
  prText.style.paddingBottom = `${h - mark}px`;
  $("#pr-marker").style.top = `${mark}px`;
}
new ResizeObserver(layout).observe(prScroll);

function renderSpeed() {
  $("#pr-speed").textContent = `${wpm} wpm`;
  document.documentElement.style.setProperty("--pfs", `${pfs}px`);
}
renderSpeed();

const maxScroll = () => Math.max(0, prScroll.scrollHeight - prScroll.clientHeight);

/** Pixels a second for the pace: the text's height per word times words a second. */
function pxPerSec() {
  const textH = prText.scrollHeight - prScroll.clientHeight; // minus the two paddings
  return (Math.max(textH, 1) / Math.max(words, 1)) * (wpm / 60);
}

function tick(/** @type {number} */ t) {
  if (!playing) return;
  // Frames can come slowly (busy machine, throttled page): time decides the distance. Only a
  // long stall (> 0.5 s) is not caught up, so the text never leaps.
  const dt = lastT ? Math.min(0.5, (t - lastT) / 1000) : 0;
  lastT = t;
  pos = Math.min(maxScroll(), pos + pxPerSec() * dt);
  prScroll.scrollTop = pos;
  if (pos >= maxScroll()) return setPlaying(false);
  requestAnimationFrame(tick);
}

function setPlaying(/** @type {boolean} */ on) {
  if (on && (!scriptId || !prText.childElementCount)) on = false;
  if (on && pos >= maxScroll() - 1) pos = 0; // at the end: play again from the top
  playing = on;
  $("#pr-play").textContent = on ? "❚❚" : "▶";
  $("#pr-play").classList.toggle("on", on);
  if (on) {
    pos = prScroll.scrollTop;
    lastT = 0;
    requestAnimationFrame(tick);
  }
}

let saveTimer = 0;
prScroll.addEventListener("scroll", () => {
  // The wheel (or a click-to-jump) moved it: carry on from there.
  if (Math.abs(prScroll.scrollTop - pos) > 2) pos = prScroll.scrollTop;
  clearTimeout(saveTimer);
  saveTimer = window.setTimeout(() => {
    if (scriptId && maxScroll() > 0) store.set(`pos.${scriptId}`, (prScroll.scrollTop / maxScroll()).toFixed(5));
  }, 300);
});

/** Moves by `lines` lines of text (negative = back). */
function nudge(/** @type {number} */ lines) {
  const lh = parseFloat(getComputedStyle(prText).lineHeight) || pfs * 1.4;
  prScroll.scrollTo({ top: Math.max(0, Math.min(maxScroll(), prScroll.scrollTop + lines * lh)), behavior: "smooth" });
}

function setPace(/** @type {number} */ d) {
  wpm = Math.min(300, Math.max(60, wpm + d));
  store.set("wpm", wpm);
  renderSpeed();
}

function setFont(/** @type {number} */ d) {
  const frac = maxScroll() > 0 ? prScroll.scrollTop / maxScroll() : 0;
  pfs = Math.min(64, Math.max(16, pfs + d));
  store.set("fs", pfs);
  renderSpeed();
  prScroll.scrollTop = pos = frac * maxScroll();
}

async function loadScripts() {
  let list = [];
  try {
    list = (await query({ kind: "scripts" })).scripts;
  } catch (e) {
    prSel.replaceChildren();
    return prompterNote(String(e));
  }
  prSel.replaceChildren(...list.map((/** @type {any} */ s) => {
    const o = /** @type {HTMLOptionElement} */ (el("option", "", s.title));
    o.value = s.id;
    return o;
  }));
  if (!list.length) {
    scriptId = "";
    prText.replaceChildren();
    return prompterNote("No scripts yet. Add one in Settings → Teleprompter (paste text, a document, or a recording).");
  }
  if (!list.some((/** @type {any} */ s) => s.id === scriptId)) scriptId = list[0].id;
  prSel.value = scriptId;
  await loadScript(scriptId);
}

async function loadScript(/** @type {string} */ id) {
  setPlaying(false);
  let s;
  try {
    s = await query({ kind: "script", id });
  } catch (e) {
    prText.replaceChildren();
    return prompterNote(String(e));
  }
  scriptId = s.id;
  localStorage.setItem("pr.script", s.id);
  words = s.body.split(/\s+/).filter(Boolean).length || 1;
  const paras = s.rich
    ? richBlocks(s.rich, new Set(s.spoken))
    : s.body.split(/\n\s*\n/).map((/** @type {string} */ t) => t.trim()).filter(Boolean).map((/** @type {string} */ t) => el("p", "", t));
  for (const p of paras) {
    p.onclick = () => prScroll.scrollTo({ top: Math.min(maxScroll(), p.offsetTop - Math.round(prScroll.clientHeight * MARK)), behavior: "smooth" });
  }
  prText.replaceChildren(...paras);
  prompterNote("");
  layout();
  prScroll.scrollTop = pos = store.get(`pos.${s.id}`, 0) * maxScroll();
}

const HEX = /^#[0-9a-f]{6}$/i;
const clamp = (/** @type {unknown} */ v, /** @type {number} */ lo, /** @type {number} */ hi, /** @type {number} */ d) => {
  const n = Number(v);
  return Number.isFinite(n) ? Math.min(hi, Math.max(lo, n)) : d;
};

/**
 * CR-29: a styled script (the document's weights, slants, colours, sizes, spacing and indents).
 * Values are set one style property at a time from validated numbers and #rrggbb colours; text
 * goes in through textContent. Styles not read aloud are dimmed.
 */
function richBlocks(/** @type {any} */ rich, /** @type {Set<number>} */ spoken) {
  const styles = Array.isArray(rich.styles) ? rich.styles : [];
  return (Array.isArray(rich.blocks) ? rich.blocks : []).map((/** @type {any} */ b) => {
    const p = el("p", "rich");
    // Prompter text is far bigger than print: spacing and indents are scaled down to match.
    p.style.marginTop = `${clamp(b.gap, 0, 3, 0) * 0.5}em`;
    p.style.marginLeft = `${Math.min(3, clamp(b.indent, 0, 12, 0) * 0.5)}em`;
    for (const r of Array.isArray(b.runs) ? b.runs : []) {
      const st = styles[r.s];
      if (!st) continue;
      const tinted = typeof st.shown === "string" && HEX.test(st.shown);
      const span = el("span", spoken.has(r.s) ? "" : tinted ? "quiet tinted" : "quiet", String(r.t ?? ""));
      if (st.bold) span.style.fontWeight = "700";
      if (st.italic) span.style.fontStyle = "italic";
      if (st.mono) span.style.fontFamily = "ui-monospace, Menlo, monospace";
      if (tinted) span.style.color = st.shown;
      // Headings stay bigger, but within reason at prompter size.
      const rel = Math.round(clamp(st.rel, 0.85, 1.35, 1) * 100) / 100;
      if (rel !== 1) span.style.fontSize = `${rel}em`;
      p.append(span);
    }
    return p;
  });
}

/** The prompter view opened: refresh the library (scripts change in Settings). */
function prompterShown() {
  layout();
  loadScripts();
}

prSel.onchange = () => loadScript(prSel.value);
$("#pr-play").onclick = () => setPlaying(!playing);
$("#pr-slower").onclick = () => setPace(-10);
$("#pr-faster").onclick = () => setPace(10);
$("#pr-smaller").onclick = () => setFont(-2);
$("#pr-bigger").onclick = () => setFont(2);
$("#pr-top").onclick = () => prScroll.scrollTo({ top: 0, behavior: "smooth" });

listen("overlay:prompter", async (/** @type {any} */ e) => {
  const { cmd, id } = e.payload;
  if (snap?.collapsed) await act({ kind: "collapse", on: false });
  if (cmd === "open") {
    scriptId = id;
    if (view !== "prompter") showView("prompter");
    else loadScripts();
    return;
  }
  if (view !== "prompter") {
    // First press shows the prompter; the next one plays.
    if (cmd === "toggle") showView("prompter");
    return;
  }
  switch (cmd) {
    case "toggle": return setPlaying(!playing);
    case "back": return nudge(-3);
    case "forward": return nudge(3);
    case "slower": return setPace(-10);
    case "faster": return setPace(10);
  }
});

async function sync() {
  const s = await act({ kind: "sync" });
  // The prompter may have asked before the capture self-test finished (first show): try again.
  if (s?.live && view === "prompter" && !prText.childElementCount) loadScripts();
  // Lists and status arrive as mirrored messages, only while the overlay is live.
  if (s?.running && s.live) {
    command({ action: "agent.sync" });
    command({ action: "instruction.list" });
    command({ action: "stack.list" });
  }
}

sync();
