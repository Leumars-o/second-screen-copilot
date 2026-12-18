// @ts-check
// CR-26 overlay page. Receive-only: it listens to events from src/overlay.rs and calls no
// commands (its capability allows only listening and window dragging).
// Events: overlay:msg (answer.start/delta/end, as sent to the phone), overlay:style
// ({font_size, notice}), overlay:interact (bool, ⌥ held).

// @ts-ignore - injected by Tauri (app.withGlobalTauri)
const listen = window.__TAURI__.event.listen;
const MAX_CARDS = 8;

const $ = (/** @type {string} */ s) => /** @type {HTMLElement} */ (document.querySelector(s));
const cards = $("#cards");

/** @type {Map<string, {el: HTMLElement, cue: string, detail: string}>} */
const answers = new Map();

function el(/** @type {string} */ tag, /** @type {string} */ cls, /** @type {string} */ text = "") {
  const e = document.createElement(tag);
  e.className = cls;
  e.textContent = text;
  return e;
}

function start(/** @type {any} */ p) {
  if (answers.has(p.answer_id)) return;
  for (const c of cards.children) c.classList.add("old");
  const card = el("div", "card");
  const model = String(p.model || "").split("/").pop();
  card.append(el("div", "meta", `${p.format}${p.shots ? ` · ${p.shots} captures` : ""} · ${model}`), el("div", "cue"), el("div", "detail"));
  cards.prepend(card);
  answers.set(p.answer_id, { el: card, cue: "", detail: "" });
  while (cards.children.length > MAX_CARDS) {
    const last = /** @type {HTMLElement} */ (cards.lastElementChild);
    for (const [id, a] of answers) if (a.el === last) answers.delete(id);
    last.remove();
  }
  cards.scrollTop = 0;
  $("#empty").hidden = true;
}

function delta(/** @type {any} */ p) {
  const a = answers.get(p.answer_id);
  if (!a) return;
  if (p.block === "detail") a.detail += p.text;
  else a.cue += p.text;
  /** @type {HTMLElement} */ (a.el.querySelector(".cue")).textContent = a.cue;
  /** @type {HTMLElement} */ (a.el.querySelector(".detail")).textContent = a.detail;
}

function end(/** @type {any} */ p) {
  const a = answers.get(p.answer_id);
  if (!a) return;
  if (p.reason !== "done") {
    a.el.append(el("div", "fail", p.reason === "cancelled" ? "Cancelled" : "The answer failed (details on the phone's Logs tab)."));
  }
  const cue = /** @type {HTMLElement} */ (a.el.querySelector(".cue"));
  if (Array.isArray(p.cues) && p.cues.length > 0) {
    const ul = document.createElement("ul");
    for (const c of p.cues) ul.append(el("li", "", c.text));
    cue.replaceChildren(ul);
  }
  if (p.fact) a.el.append(el("div", "fact", p.fact));
}

listen("overlay:msg", (/** @type {any} */ e) => {
  const m = e.payload;
  if (m.type === "answer.start") start(m.payload);
  else if (m.type === "answer.delta") delta(m.payload);
  else if (m.type === "answer.end") end(m.payload);
});

listen("overlay:style", (/** @type {any} */ e) => {
  document.documentElement.style.setProperty("--fs", `${e.payload.font_size}px`);
  const n = $("#notice");
  n.textContent = e.payload.notice || "";
  n.hidden = !e.payload.notice;
});

listen("overlay:interact", (/** @type {any} */ e) => document.body.classList.toggle("interactive", !!e.payload));
