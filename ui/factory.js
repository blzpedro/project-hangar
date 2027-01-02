// Factory area: the "Servers | Factory" switcher, the isometric floor, the
// "Needs you" panel and the request / answer dialogs. Data comes only from
// /api/factory/*; every API string is set as text, never as HTML.
(() => {
"use strict";

const STATIONS = ["queue", "plan", "code", "review", "ci", "ready"];
const NAMES = ["Queue", "Plan", "Code", "Review", "CI", "Ready"];
const STATE_TEXT = { work: "Agent working", you: "Needs you", queued: "Waiting its turn", bad: "Paused or failed", done: "PR ready", off: "Stopped" };
const CHOICE_TEXT = { approve: "Approve", change: "Request changes", drop: "Drop" };
const LINE_COLORS = ["#4a7dff", "#1e9a9f", "#8a55e0", "#c2628a", "#b7791f", "#3f8f52"];
const store = {
  get(k) { try { return localStorage.getItem(k); } catch (e) { return null; } },
  set(k, v) { try { localStorage.setItem(k, v); } catch (e) {} },
};

// ── DOM helpers ──────────────────────────────────────────────────────────
function h(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e[k] = v;
    else if (k === "mark") e.style.setProperty("--mark", v);
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const kid of kids.flat(Infinity)) if (kid !== null && kid !== undefined && kid !== false) e.append(kid);
  return e;
}
const replace = (el, ...kids) => el.replaceChildren(...kids.flat(Infinity).filter(Boolean));
const ago = (iso) => {
  const t = Date.parse(iso);
  if (!t) return "";
  const m = Math.round((Date.now() - t) / 60000);
  return m < 1 ? "now" : m < 60 ? `${m} min` : m < 48 * 60 ? `${Math.round(m / 60)} h` : `${Math.round(m / 1440)} d`;
};
const safeUrl = (u) => typeof u === "string" && /^https?:\/\//i.test(u) ? u : null;

// ── State ────────────────────────────────────────────────────────────────
let data = null;          // last good /api/factory/state
let available = false;
let fetchError = null;
let area = store.get("hangar-area") === "factory" ? "factory" : "servers";
let lineFilter = null;
let sel = null;           // piece id shown in the panel
let panelClosed = false;  // the user dismissed "Needs you"
let detail = null;        // { id, data, error, at, stamp }
const drafts = new Map(); // question key → reason being typed
const qError = new Map(); // question key → last answer error
const busy = new Set();   // question keys / run ids with a POST in flight
const changing = new Set();

const pieces = () => data ? data.pieces : [];
const questions = () => data ? data.questions : [];
const pieceById = (id) => pieces().find(p => p.id === id);
const lineOf = (run) => (pieceById(run) || {}).line;
const lineColor = (line) => {
  const i = data ? data.lines.indexOf(line) : -1;
  return LINE_COLORS[(i < 0 ? 0 : i) % LINE_COLORS.length];
};
const lineName = (line) => (data && data.names[line]) || line;
const initials = (s) => {
  const w = String(s).split(/[^A-Za-z0-9À-ÿ]+/).filter(Boolean);
  return ((w[0] || "?")[0] + ((w[1] || "")[0] || (w[0] || "").slice(1, 2))).toUpperCase();
};
/** Pieces on the floor: everything but "off", and only the 3 newest done ones. */
function floorPieces() {
  let done = 0;
  return pieces().filter(p => p.state !== "off" && (p.state !== "done" || ++done <= 3));
}
const stationOf = (p) => Math.max(0, STATIONS.indexOf(p.station));

// ── Static DOM ───────────────────────────────────────────────────────────
const shell = document.querySelector(".shell");
const sidebar = document.querySelector(".sidebar");
const badge = h("span", { class: "fx-badge", hidden: true });
const segServers = h("button", { type: "button", role: "radio", title: "Servers", onclick: () => setArea("servers") },
  h("span", { class: "fx-long" }, "Servers"), h("span", { class: "fx-short" }, "S"));
const segFactory = h("button", { type: "button", role: "radio", title: "Factory", onclick: () => setArea("factory") },
  h("span", { class: "fx-long" }, "Factory"), h("span", { class: "fx-short" }, "F"), badge);
const switcher = h("div", { class: "segmented fx-switch", role: "radiogroup", "aria-label": "Area", hidden: true }, segServers, segFactory);
const side = h("div", { class: "fx-side" });
sidebar.querySelector(".sb-top").after(switcher, side);

const pill = h("button", { type: "button", class: "fx-pill", hidden: true, onclick: () => { sel = null; panelClosed = false; update(); } });
const newBtn = h("button", { type: "button", class: "btn primary", onclick: () => openRequest() }, "New request");
const canvas = h("canvas", { class: "fx-gl", "aria-label": "Factory floor" });
const over = h("div", { class: "fx-over" });
const tip = h("div", { class: "fx-tip", hidden: true });
const zoomBar = h("div", { class: "fx-zoom" },
  h("button", { type: "button", "aria-label": "Zoom in", onclick: () => zoomAt(1.25) }, "+"),
  h("button", { type: "button", "aria-label": "Zoom out", onclick: () => zoomAt(0.8) }, "−"),
  h("button", { type: "button", onclick: () => { userMoved = false; fit(); draw(); } }, "Fit"));
const banner = h("div", { class: "fx-banner", role: "status", hidden: true });
const empty = h("div", { class: "fx-empty", hidden: true });
const panelTitle = h("b");
const panelBack = h("button", { type: "button", onclick: () => { sel = null; update(); } }, "‹ Needs you");
const panelBody = h("div", { class: "fx-pbody" });
const panel = h("aside", { class: "fx-panel", hidden: true, "aria-label": "Factory details" },
  h("div", { class: "fx-phead" }, panelTitle, panelBack,
    h("button", { type: "button", "aria-label": "Close", onclick: () => closePanel() }, "×")),
  panelBody);
const stage = h("div", { class: "fx-stage" }, canvas, over, tip, zoomBar, banner, empty, panel);
const appEl = h("div", { class: "app fx-app" },
  h("header", { class: "top" }, h("div", { class: "brand" }, h("h1", null, "Factory"), pill), h("span", { class: "grow" }), newBtn),
  stage);
shell.append(appEl);

const visible = () => area === "factory" && available && !document.hidden;

function setArea(a) {
  area = a;
  store.set("hangar-area", a);
  applyArea();
  if (a === "factory") poll();
}
function applyArea() {
  const on = area === "factory" && available;
  switcher.hidden = !available;
  shell.classList.toggle("factory", on);
  segServers.setAttribute("aria-checked", String(!on));
  segFactory.setAttribute("aria-checked", String(on));
  if (on) { startFloor(); update(); } else { stopLoop(); }
}

// ── Polling ──────────────────────────────────────────────────────────────
let timer = 0, polling = false, again = false;
async function poll() {
  clearTimeout(timer);
  if (polling) { again = true; return; }
  polling = true;
  try {
    const r = await fetch("/api/factory/state");
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    const s = await r.json();
    fetchError = null;
    const was = available;
    available = !!s.available;
    if (available) {
      data = { ...s, lines: s.lines || [], names: s.names || {}, pending: s.pending || [], chats: s.chats || [], pieces: s.pieces || [], questions: s.questions || [], quota: s.quota || [], machine: s.machine || {} };
    }
    if (was !== available) applyArea(); else if (area === "factory" && available) update(); else updateBadge();
    if (visible()) refreshDetail();
  } catch (e) {
    fetchError = String(e.message || e);
    if (visible()) update();
  }
  polling = false;
  if (again) { again = false; return poll(); }
  timer = setTimeout(poll, visible() ? 4000 : 30000);
}
document.addEventListener("visibilitychange", () => {
  if (document.hidden) stopLoop();
  else { poll(); if (visible()) { wake(); } }
});

async function post(url, body) {
  try {
    const r = await (await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })).json();
    return r && r.ok ? r : { ok: false, error: (r && r.error) || "The request failed." };
  } catch (e) { return { ok: false, error: "No answer from the app." }; }
}

// ── Rendering ────────────────────────────────────────────────────────────
function updateBadge() {
  const n = questions().length;
  badge.hidden = !n; badge.textContent = n;
}
const sigs = new Map();
/** Rebuild a region only when what it shows changed (keeps focus and scroll). */
function changed(key, value) {
  const s = JSON.stringify(value);
  if (sigs.get(key) === s) return false;
  sigs.set(key, s);
  return true;
}
function update() {
  updateBadge();
  if (area !== "factory" || !available || !data) return;
  if (lineFilter && !data.lines.includes(lineFilter)) lineFilter = null;
  if (sel && !pieceById(sel) && !(detail && detail.id === sel && detail.data)) sel = null;
  const n = questions().length;
  if (!n) panelClosed = false;
  pill.hidden = !n; pill.textContent = n + (n === 1 ? " needs you" : " need you");
  updateSide();
  updateBanner();
  updatePanel();
  updateFloor();
}
function updateBanner() {
  const msg = fetchError
    ? `Can't reach the Factory (${fetchError}). Showing what was read ${ago(data.readAt) || "earlier"} ago.`
    : data.error || "";
  banner.hidden = !msg; banner.textContent = msg;
  const nothing = !floorPieces().length && !questions().length;
  empty.hidden = !nothing || !!data.error || listMode;
  if (changed("empty", [nothing, data.lines.length])) {
    replace(empty, h("b", null, "The floor is empty"),
      data.lines.length
        ? h("button", { type: "button", class: "btn primary", onclick: () => openRequest() }, "New request")
        : h("span", null, "No line is set up yet."));
  }
  newBtn.disabled = !data.lines.length;
}
function updateSide() {
  const qs = questions();
  const history = pieces().filter(p => (p.state === "off" || p.state === "done") && (!lineFilter || p.line === lineFilter)).slice(0, 40);
  if (!changed("side", [data.lines, data.names, data.pending, data.chats.map(c => [c.id, c.title, c.state]), lineFilter, sel, qs.map(q => lineOf(q.run)), history.map(p => [p.id, p.title, p.state])])) return;
  const lineBtn = (line) => {
    const n = qs.filter(q => !line || lineOf(q.run) === line).length;
    return h("div", { class: "projwrap" }, h("button", {
      type: "button", class: "proj" + (lineFilter === line ? " active" : ""), title: line ? lineName(line) : "All projects",
      onclick: () => { lineFilter = line; update(); },
    },
      h("span", { class: "fx-mark", mark: line ? lineColor(line) : null }, line ? initials(lineName(line)) : "All"),
      h("span", { class: "pbody" }, h("span", { class: "pname" }, line ? lineName(line) : "All projects")),
      n ? h("span", { class: "fx-badge" }, String(n)) : null));
  };
  const top = side.scrollTop;
  replace(side,
    h("div", { class: "sb-title" }, h("span", null, "Projects")),
    data.lines.length ? [lineBtn(null), data.lines.map(lineBtn)] : h("div", { class: "fx-none" }, "No lines yet"),
    h("div", { class: "sb-title" }, h("span", null, "Conversations · outside the line")),
    data.chats.length ? data.chats.map(c => h(c.url ? "a" : "div", { class: "fx-chat" + (c.state === "you" ? " you" : ""), href: c.url, target: c.url ? "_blank" : null, rel: "noreferrer", title: c.title },
      h("b", null, c.title), h("small", null, c.project + " · " + (c.state === "you" ? "waiting for you" : "working"))))
      : h("div", { class: "fx-none" }, "None in progress"),
    data.pending.length ? [h("div", { class: "sb-title" }, h("span", null, "Needs setup")),
      data.pending.map(p => h("div", { class: "fx-pending" }, h("b", null, p.name), h("small", null, p.needs)))] : null,
    h("div", { class: "sb-title" }, h("span", null, "History")),
    history.length ? history.map(p => pieceRow(p)) : h("div", { class: "fx-none" }, "Nothing finished yet"));
  side.scrollTop = top;
}
function pieceRow(p) {
  return h("button", { type: "button", class: "fx-hist" + (sel === p.id ? " active" : ""), title: `${p.title} · ${STATE_TEXT[p.state] || p.state}`, onclick: () => select(p.id) },
    h("i", { class: "fx-dot " + p.state }), h("span", null, p.title));
}

// ── Panel ────────────────────────────────────────────────────────────────
function select(id) {
  sel = id;
  detail = null;
  update();
  refreshDetail();
}
function closePanel() {
  if (sel) sel = null;
  panelClosed = true;
  update();
}
const qKey = (q) => `${q.run}\n${q.name}`;
function questionCard(q, withTitle) {
  const key = qKey(q), piece = pieceById(q.run), line = piece && piece.line;
  const waiting = busy.has(key);
  const answer = async (choice, reason) => {
    busy.add(key); qError.delete(key); update();
    const r = await post("/api/factory/answer", { run: q.run, name: q.name, choice, ...(reason ? { reason } : {}) });
    busy.delete(key);
    if (r.ok) { drafts.delete(key); changing.delete(key); if (data) data.questions = data.questions.filter(x => qKey(x) !== key); }
    else qError.set(key, r.error);
    update(); poll();
  };
  const pick = (choice) => {
    if (choice === "change") { changing.add(key); update(); const t = panelBody.querySelector(`textarea[data-k="${CSS.escape(key)}"]`); if (t) t.focus(); }
    else if (choice === "drop") confirmDialog("Drop this piece?", (piece && piece.title) || q.title, "Drop", () => answer("drop"));
    else answer(choice);
  };
  let form;
  if (changing.has(key)) {
    const box = h("textarea", { "data-k": key, placeholder: "What should change?", "aria-label": "What should change" });
    box.value = drafts.get(key) || "";
    const send = h("button", { type: "button", class: "btn primary", disabled: waiting || !box.value.trim(), onclick: () => answer("change", box.value.trim()) }, waiting ? "Sending…" : "Send");
    box.oninput = () => { drafts.set(key, box.value); send.disabled = !box.value.trim(); };
    form = [box, h("div", { class: "fx-row" },
      h("button", { type: "button", class: "btn", disabled: waiting, onclick: () => { changing.delete(key); update(); } }, "Back"), send)];
  } else {
    form = h("div", { class: "fx-row" }, (q.choices || []).map(c => h("button", {
      type: "button", disabled: waiting, onclick: () => pick(c),
      class: "btn" + (c === "approve" ? " primary" : c === "drop" ? " danger" : ""),
    }, CHOICE_TEXT[c] || c)));
  }
  return h("div", { class: "fx-q" },
    h("div", { class: "fx-pj" }, h("i", { mark: lineColor(line) }), h("span", null, [line && lineName(line), q.kind].filter(Boolean).join(" · ")),
      h("time", { title: q.askedAt }, ago(q.askedAt))),
    withTitle ? h("button", { type: "button", class: "title", onclick: () => select(q.run) }, (piece && piece.title) || q.title) : null,
    q.title && !(piece && piece.title === q.title) ? h("div", { class: "title" }, q.title) : null,
    q.text ? h("div", { class: "fx-text" }, q.text) : null,
    form,
    h("div", { class: "fx-err", role: "alert" }, qError.get(key) || ""));
}
const qSig = (q) => [q.run, q.name, q.kind, q.title, q.text, q.choices, changing.has(qKey(q)), busy.has(qKey(q)), qError.get(qKey(q)), ago(q.askedAt), (pieceById(q.run) || {}).title];

function updatePanel() {
  const p = sel && (pieceById(sel) || (detail && detail.id === sel && detail.data && detail.data.piece));
  const qs = questions().filter(q => !lineFilter || lineOf(q.run) === lineFilter);
  const show = !!p || (!panelClosed && qs.length > 0);
  const wasHidden = panel.hidden;
  panel.hidden = !show;
  if (wasHidden === show && !userMoved) fit();
  if (!show) { sigs.delete("panel"); return; }
  panelTitle.textContent = p ? "Piece" : `Needs you · ${qs.length}`;
  panelBack.hidden = !(p && questions().length);
  const d = p && detail && detail.id === p.id ? detail : null;
  const mine = p ? questions().filter(q => q.run === p.id) : qs;
  if (!changed("panel", [p, mine.map(qSig), d && d.data, d && d.error, p && busy.has(p.id), p && qError.get(p.id)])) return;
  const focus = document.activeElement && panelBody.contains(document.activeElement) ? document.activeElement : null;
  const focusKey = focus && focus.getAttribute("data-k"), caret = focusKey ? focus.selectionStart : 0;
  const open = new Set([...panelBody.querySelectorAll("details[open]")].map(x => x.getAttribute("data-k")));
  const top = panelBody.dataset.view === (p ? p.id : "") ? panelBody.scrollTop : 0;
  panelBody.dataset.view = p ? p.id : "";
  replace(panelBody, p ? pieceView(p, d, mine, open) : mine.map(q => questionCard(q, true)));
  panelBody.scrollTop = top;
  if (focusKey) {
    const t = panelBody.querySelector(`textarea[data-k="${CSS.escape(focusKey)}"]`);
    if (t) { t.focus(); t.setSelectionRange(caret, caret); }
  }
}

function pieceView(p, d, mine, open) {
  const at = stationOf(p), full = d && d.data;
  const det = (key, title, ...body) => h("details", { "data-k": key, open: open.has(key) }, h("summary", null, title), body);
  const url = safeUrl(p.pr);
  const cancellable = ["running", "waiting", "paused"].includes(p.status);
  const stepState = (s) => /fail|error|paused/i.test(s) ? "bad" : /run/i.test(s) ? "work" : /wait/i.test(s) ? "you" : /complete|done|success|ok/i.test(s) ? "done" : "";
  return [
    h("div", { class: "fx-pj" }, h("i", { mark: lineColor(p.line) }), h("span", null, lineName(p.line)), h("time", { title: p.updatedAt }, ago(p.updatedAt))),
    h("h2", null, p.title),
    h("div", { class: "fx-bar", title: NAMES[at] }, STATIONS.map((s, i) => h("i", { class: i < at ? "ok" : i === at ? p.state : "", title: NAMES[i] }))),
    h("div", { class: "fx-say " + p.state }, `${NAMES[at]} · ${STATE_TEXT[p.state] || p.state}`),
    p.detail ? h("div", { class: "fx-text" }, p.detail) : null,
    url ? h("div", null, h("a", { href: url, target: "_blank", rel: "noreferrer" }, "Open pull request ↗")) : null,
    mine.map(q => questionCard(q, false)),
    full && full.feedback ? det("feedback", "Feedback", h("div", { class: "fx-text" }, full.feedback)) : null,
    full && (full.steps || []).length ? det("steps", `Steps (${full.steps.length})`,
      h("div", { class: "fx-text" }, full.steps.map((s, i) => {
        const row = [h("i", { class: "fx-dot " + stepState(s.status), title: s.status }), h("span", null, s.name),
          h("small", { title: s.startedAt }, s.endedAt ? ago(s.endedAt) : s.status)];
        return s.text
          ? h("details", { class: "fx-stepd", "data-k": "step" + i, open: open.has("step" + i) }, h("summary", { class: "fx-step" }, row), h("div", { class: "fx-text" }, s.text))
          : h("div", { class: "fx-step" }, row);
      }))) : null,
    full && (full.notes || []).length ? det("notes", `Notes (${full.notes.length})`, h("div", { class: "fx-text" }, full.notes.join("\n"))) : null,
    !d || (!d.data && !d.error) ? h("div", { class: "fx-none" }, "Loading…") : null,
    d && d.error ? h("div", { class: "fx-err" }, d.error) : null,
    cancellable ? h("div", { class: "fx-row" }, h("button", {
      type: "button", class: "btn danger", disabled: busy.has(p.id),
      onclick: () => confirmDialog("Cancel this piece?", p.title, "Cancel piece", async () => {
        busy.add(p.id); qError.delete(p.id); update();
        const r = await post("/api/factory/cancel", { run: p.id });
        busy.delete(p.id);
        if (!r.ok) qError.set(p.id, r.error);
        update(); poll();
      }, "Keep"),
    }, busy.has(p.id) ? "Cancelling…" : "Cancel piece")) : null,
    h("div", { class: "fx-err", role: "alert" }, qError.get(p.id) || ""),
  ];
}

let detailBusy = false;
async function refreshDetail() {
  const id = sel;
  if (!id || detailBusy) return;
  const p = pieceById(id);
  const stamp = p ? `${p.updatedAt} ${p.status} ${p.station}` : "";
  // Each read costs the app a subprocess: only when the piece moved, or now and then.
  if (detail && detail.id === id && detail.stamp === stamp && Date.now() - detail.at < 12000) return;
  detailBusy = true;
  let next;
  try {
    const r = await (await fetch("/api/factory/piece?id=" + encodeURIComponent(id))).json();
    next = r.ok ? { data: r, error: null } : { data: null, error: r.error || "Could not read this piece." };
  } catch (e) { next = { data: null, error: "Could not read this piece." }; }
  detailBusy = false;
  if (sel !== id) return refreshDetail();
  detail = { id, stamp, at: Date.now(), ...next };
  updatePanel();
}

// ── Dialogs ──────────────────────────────────────────────────────────────
let dialog = null;
function openDialog(title, body, buttons) {
  closeDialog();
  const back = document.activeElement;
  const el = h("div", { class: "modal" }, h("div", { class: "sheet confirm fx-sheet", role: "dialog", "aria-modal": "true", "aria-label": title },
    h("header", null, h("h2", null, title)), h("div", { class: "confirm-body" }, body), h("footer", null, buttons)));
  el.onclick = (e) => { if (e.target === el && !el.dataset.busy) closeDialog(); };
  document.body.append(el);
  document.body.classList.add("modal-open");
  dialog = { el, back };
  return el;
}
function closeDialog() {
  if (!dialog) return;
  dialog.el.remove();
  if (dialog.back && dialog.back.isConnected) dialog.back.focus();
  dialog = null;
  document.body.classList.remove("modal-open");
}
function confirmDialog(title, text, label, go, keep = "Cancel") {
  const no = h("button", { type: "button", onclick: closeDialog }, keep);
  openDialog(title, h("p", null, text || ""), [no, h("button", { type: "button", class: "danger-btn", onclick: () => { closeDialog(); go(); } }, label)]);
  no.focus();
}
function openRequest() {
  if (!data || !data.lines.length) return;
  const line = h("select", null, data.lines.map(l => h("option", { value: l }, lineName(l))));
  line.value = lineFilter || data.lines[0];
  const title = h("input", { type: "text", maxlength: "200", autocomplete: "off" });
  const text = h("textarea", { rows: "6" });
  const err = h("div", { class: "fx-err", role: "alert" });
  const ok = h("button", { type: "button", class: "primary-btn", disabled: true }, "Start");
  const no = h("button", { type: "button", onclick: closeDialog }, "Cancel");
  title.oninput = text.oninput = () => { ok.disabled = !title.value.trim() || !text.value.trim(); };
  const el = openDialog("New request", [h("label", null, "Project", line), h("label", null, "Title", title), h("label", null, "What should be done?", text), err], [no, ok]);
  ok.onclick = async () => {
    ok.disabled = no.disabled = true; el.dataset.busy = "1"; ok.textContent = "Starting…"; err.textContent = "";
    const r = await post("/api/factory/start", { line: line.value, title: title.value.trim(), request: text.value.trim() });
    delete el.dataset.busy;
    if (r.ok) { if (dialog && dialog.el === el) closeDialog(); poll(); return; }
    ok.disabled = no.disabled = false; ok.textContent = "Start"; err.textContent = r.error;
  };
  title.focus();
}
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (dialog) { e.stopPropagation(); if (!dialog.el.dataset.busy) closeDialog(); }
  else if (area === "factory" && available && !panel.hidden && !document.querySelector(".modal:not([hidden])")) closePanel();
}, true);

// ═════════════════════════════ The floor ═════════════════════════════════
// Isometric, orthographic camera; every shape is a box, cylinder or cone.
const E = Math.atan(1 / Math.SQRT2), se = Math.sin(E), ce = Math.cos(E), q = Math.SQRT1_2;
const R = [q, 0, -q], U = [-se * q, ce, -se * q], F = [-ce * q, -se, -ce * q];
const dot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const at = (u, v, y = 0) => [(u + v) * q, y, (v - u) * q]; // screen-ish floor coords → world
const add = (a, x, y, z) => [a[0] + x, a[1] + y, a[2] + z];
const cam = { x: 0, y: 0, z: 30 };
let W = 1, H = 1, userMoved = false;
const project = (p) => [(dot(p, R) - cam.x) * cam.z + W / 2, H / 2 - (dot(p, U) - cam.y) * cam.z];
const POINTS = [at(-18.6, 0), ...[0, 1, 2, 3, 4].map(i => at(-12 + i * 6.6, i % 2 ? 3 : -3))];
const SLOTS = [[1.15, 0.1], [0.1, 1.15], [1.25, 1.25], [-1, 1.5], [1.5, -1]];
const ROW = 13.6;
const tankU = (i) => -5.6 - (tankCount - 1 - i) * 5;
const MACH = [{ key: "memory", name: "Memory", u: 1.4 }, { key: "cpu", name: "CPU", u: 6.4 }, { key: "disk", name: "Disk", u: 11.4 }];
let tankCount = 0;

function fit() {
  const minU = Math.min(-21.6, tankCount ? tankU(0) - 3 : 0), maxU = 17.8, minY = -10.4, maxY = 6;
  const cover = !panel.hidden && W > 700 ? 340 : 0;
  cam.z = Math.max(6, Math.min((W - cover) / (maxU - minU), H / (maxY - minY)));
  cam.x = (minU + maxU) / 2 + cover / 2 / cam.z;
  cam.y = (minY + maxY) / 2;
}
function zoomAt(f, x = W / 2, y = H / 2) {
  userMoved = true;
  const z = Math.max(6, Math.min(110, cam.z * f)), wx = cam.x + (x - W / 2) / cam.z, wy = cam.y - (y - H / 2) / cam.z;
  cam.z = z; cam.x = wx - (x - W / 2) / z; cam.y = wy + (y - H / 2) / z;
  draw();
}

// ── WebGL ────────────────────────────────────────────────────────────────
const VS = `attribute vec3 p,n;uniform vec3 pos,scl,R,U,F;uniform vec2 rot,cen,half_;uniform float zoom;varying vec3 vn;
vec3 turn(vec3 v){float c=cos(rot.x),s=sin(rot.x);v=vec3(c*v.x-s*v.y,s*v.x+c*v.y,v.z);c=cos(rot.y);s=sin(rot.y);return vec3(c*v.x+s*v.z,v.y,-s*v.x+c*v.z);}
void main(){vec3 w=turn(p*scl)+pos;vn=normalize(turn(n/scl));gl_Position=vec4((dot(w,R)-cen.x)*zoom/half_.x,(dot(w,U)-cen.y)*zoom/half_.y,dot(w,F)/120.,1.);}`;
const FS = `precision mediump float;varying vec3 vn;uniform vec4 col;uniform float glow;
void main(){float d=max(dot(normalize(vn),normalize(vec3(.25,.9,.55))),0.);gl_FragColor=vec4(col.rgb*mix(.52+.62*d,1.,glow),col.a);}`;
let gl = null, L = {}, AP = 0, AN = 0, CUBE, CYL, CONE, boundMesh = null, glass = [];
let listMode = false, floorStarted = false;

function initGL() {
  gl = canvas.getContext("webgl", { antialias: true, alpha: false, powerPreference: "low-power" });
  if (!gl) return false;
  const shader = (type, src) => {
    const o = gl.createShader(type); gl.shaderSource(o, src); gl.compileShader(o);
    if (!gl.getShaderParameter(o, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(o));
    return o;
  };
  const pr = gl.createProgram();
  gl.attachShader(pr, shader(gl.VERTEX_SHADER, VS)); gl.attachShader(pr, shader(gl.FRAGMENT_SHADER, FS));
  gl.linkProgram(pr); gl.useProgram(pr);
  for (const k of ["pos", "scl", "R", "U", "F", "rot", "cen", "half_", "zoom", "col", "glow"]) L[k] = gl.getUniformLocation(pr, k);
  AP = gl.getAttribLocation(pr, "p"); AN = gl.getAttribLocation(pr, "n");
  gl.enableVertexAttribArray(AP); gl.enableVertexAttribArray(AN);
  const mesh = (a) => { const b = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, b); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(a), gl.STATIC_DRAW); return { b, n: a.length / 6 }; };
  const tri = (out, vs, n) => { for (const v of vs) out.push(...v, ...n); };
  const cube = [];
  for (let a = 0; a < 3; a++) for (const s of [-1, 1]) {
    const n = [0, 0, 0]; n[a] = s;
    const b = (a + 1) % 3, c = (a + 2) % 3;
    const v = (i, j) => { const o = [0, 0, 0]; o[a] = s * 0.5; o[b] = i * 0.5; o[c] = j * 0.5; return o; };
    tri(cube, [v(-1, -1), v(1, -1), v(1, 1), v(-1, -1), v(1, 1), v(-1, 1)], n);
  }
  const round = (top) => {
    const o = [], N = 28;
    for (let i = 0; i < N; i++) {
      const a = i / N * 6.2832, b = (i + 1) / N * 6.2832, m = (a + b) / 2;
      const ring = (t, y, r) => [Math.cos(t) * r, y, Math.sin(t) * r];
      const A = ring(a, -0.5, 0.5), B = ring(b, -0.5, 0.5), C = ring(b, 0.5, 0.5 * top), D = ring(a, 0.5, 0.5 * top);
      tri(o, [A, B, C, A, C, D], [Math.cos(m), top ? 0 : 0.5, Math.sin(m)]);
      tri(o, [[0, -0.5, 0], A, B], [0, -1, 0]);
      if (top) tri(o, [[0, 0.5, 0], D, C], [0, 1, 0]);
    }
    return mesh(o);
  };
  CUBE = mesh(cube); CYL = round(1); CONE = round(0);
  return true;
}
const hex = (s, a = 1) => [parseInt(s.slice(1, 3), 16) / 255, parseInt(s.slice(3, 5), 16) / 255, parseInt(s.slice(5, 7), 16) / 255, a];
const mix = (a, b, t) => a.map((v, i) => i < 3 ? v + (b[i] - v) * t : v);
function shape(m, p, s, c, o = {}) {
  if (c[3] < 1 && !o.now) { glass.push([m, p, s, c, { ...o, now: 1 }]); return; }
  if (boundMesh !== m) {
    boundMesh = m; gl.bindBuffer(gl.ARRAY_BUFFER, m.b);
    gl.vertexAttribPointer(AP, 3, gl.FLOAT, false, 24, 0); gl.vertexAttribPointer(AN, 3, gl.FLOAT, false, 24, 12);
  }
  gl.uniform3fv(L.pos, p); gl.uniform3fv(L.scl, s); gl.uniform2f(L.rot, o.tilt || 0, o.yaw || 0);
  gl.uniform4fv(L.col, c); gl.uniform1f(L.glow, o.glow || 0); gl.drawArrays(gl.TRIANGLES, 0, m.n);
}
const box = (p, s, c, o) => shape(CUBE, p, s, c, o), cyl = (p, s, c, o) => shape(CYL, p, s, c, o), cone = (p, s, c, o) => shape(CONE, p, s, c, o);

const AMBER = hex("#f0b44d"), RED = hex("#ff6b74"), GREEN = hex("#6fe3a8"), BLUE = hex("#5cc8ff");
const PALETTES = {
  dark: { floor: "#121316", grid: "#1f232b", plate: "#2a2e37", edge: "#3a404c", metal: "#8b93a3", dark: "#4a505d", light: "#c3c9d4", belt: "#23262d", chev: "#59617a" },
  light: { floor: "#e9eaee", grid: "#d9dbe2", plate: "#ffffff", edge: "#c3c8d4", metal: "#98a0b0", dark: "#6d7484", light: "#d5dae4", belt: "#c9cdd7", chev: "#8d95a8" },
};
let COL = {};
function paintPalette() {
  const p = PALETTES[document.documentElement.dataset.theme === "light" ? "light" : "dark"];
  COL = Object.fromEntries(Object.entries(p).map(([k, v]) => [k, hex(v)]));
}
new MutationObserver(() => { if (floorStarted) { paintPalette(); draw(); } })
  .observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });

// ── Pieces on the floor (position memory between polls) ───────────────────
const actors = new Map(); // id → { p, station, slot, move, born }
let synced = false, rocket = null, clock = 0;
function freeSlot(station, but) {
  const used = new Set([...actors.values()].filter(a => a !== but && a.station === station).map(a => a.slot));
  let k = 0; while (used.has(k)) k++;
  return k;
}
function slotPos(station, k) {
  const c = POINTS[station];
  if (station === 0) { const x = (k % 2) * 1.05 - 0.5; return add(c, x, 0.22 + Math.floor(k / 2) * 0.74, -x * 0.2); }
  const s = SLOTS[k % SLOTS.length];
  return add(c, s[0], 0.62 + Math.floor(k / SLOTS.length) * 0.75, s[1]);
}
const corner = (a, b) => [b[0], a[1], a[2]]; // belts run along x, then z
function route(from, to, start, end) {
  const pts = [start], y = 0.62, dir = to > from ? 1 : -1;
  const push = (c) => pts.push([c[0], y, c[2]]);
  push(POINTS[from]);
  for (let i = from; i !== to; i += dir) {
    const a = POINTS[Math.min(i, i + dir)], b = POINTS[Math.max(i, i + dir)];
    push(corner(a, b)); push(POINTS[i + dir]);
  }
  pts.push(end);
  return pts;
}
function along(pts, k) {
  const d = [];
  let total = 0;
  for (let i = 1; i < pts.length; i++) { const l = Math.hypot(pts[i][0] - pts[i - 1][0], pts[i][2] - pts[i - 1][2]); d.push(l); total += l; }
  let x = k * total;
  for (let i = 0; i < d.length; i++) {
    if (x <= d[i] || i === d.length - 1) {
      const t = d[i] ? Math.min(x / d[i], 1) : 1;
      return pts[i].map((v, j) => v + (pts[i + 1][j] - v) * t);
    }
    x -= d[i];
  }
  return pts[pts.length - 1];
}
const posOf = (a) => !a.move ? slotPos(a.station, a.slot) : along(a.move.pts, a.move.k * a.move.k * (3 - 2 * a.move.k));
function syncActors() {
  const list = floorPieces(), ids = new Set(list.map(p => p.id));
  for (const id of actors.keys()) if (!ids.has(id)) actors.delete(id);
  // Oldest first, so the newest piece is the one that stacks or takes the spare slot.
  for (const p of [...list].reverse()) {
    const station = stationOf(p);
    let a = actors.get(p.id);
    if (!a) {
      a = { p, station, slot: 0, move: null, born: synced ? 0 : 1 };
      a.slot = freeSlot(station, a);
      actors.set(p.id, a);
    } else {
      const done = p.state === "done" && a.p.state !== "done";
      a.p = p;
      if (a.station !== station) {
        const from = posOf(a), was = a.station;
        a.station = station; a.slot = freeSlot(station, a);
        a.move = { k: 0, secs: 1.4 + 0.5 * Math.abs(station - was), pts: route(was, station, from, slotPos(station, a.slot)) };
      }
      if (done && synced) rocket = { t: 0, color: lineColor(p.line) };
    }
  }
  // Close the gaps left by pieces that moved on.
  for (let s = 0; s < POINTS.length; s++) {
    const there = [...actors.values()].filter(a => a.station === s);
    if (!there.some(a => a.move)) there.sort((x, y) => x.slot - y.slot).forEach((a, i) => { a.slot = i; });
  }
  synced = true;
}

// ── Scene ────────────────────────────────────────────────────────────────
function floorGrid() {
  for (let k = -42; k <= 42; k += 3) { box([k, -0.75, 0], [0.04, 0.02, 90], COL.grid, { glow: 1 }); box([0, -0.75, k], [90, 0.02, 0.04], COL.grid, { glow: 1 }); }
}
function belt(a, b, running) {
  const dx = b[0] - a[0], dz = b[2] - a[2], len = Math.hypot(dx, dz), yaw = Math.atan2(-dz, dx), mx = (a[0] + b[0]) / 2, mz = (a[2] + b[2]) / 2;
  box([mx, -0.12, mz], [len + 0.9, 0.22, 0.95], COL.belt, { yaw });
  for (const s of [-0.52, 0.52]) box([mx + Math.sin(yaw) * s, 0.04, mz + Math.cos(yaw) * s], [len + 0.9, 0.12, 0.09], COL.edge, { yaw });
  for (let d = running ? (clock * 1.4) % 1 : 0.5; d < len; d += 1) { const t = d / len; box([a[0] + dx * t, 0, a[2] + dz * t], [0.14, 0.03, 0.6], COL.chev, { yaw }); }
}
function station(i, here) {
  const c = POINTS[i], bad = here.some(a => a.p.state === "bad"), you = here.some(a => a.p.state === "you");
  const on = here.some(a => a.p.state === "work"), t = on ? clock : 0;
  box(add(c, 0, -0.38, 0), [4.5, 0.5, 4.5], hover && hover.station === i ? COL.edge : COL.plate);
  const rim = bad ? RED : you ? AMBER : null;
  if (rim) {
    const r = mix(COL.plate, rim, 0.55 + 0.45 * (0.5 + 0.5 * Math.sin(clock * 4)));
    for (const [x, z, w, d] of [[0, 2.25, 4.6, 0.12], [0, -2.25, 4.6, 0.12], [2.25, 0, 0.12, 4.6], [-2.25, 0, 0.12, 4.6]]) box(add(c, x, -0.11, z), [w, 0.1, d], r, { glow: 1 });
  }
  const b = add(c, -0.75, 0, -0.75);
  if (i === 1) { // drafting table
    for (const x of [-0.8, 0.8]) for (const z of [-0.55, 0.55]) box(add(b, x, 0.3, z), [0.14, 0.9, 0.14], COL.dark);
    box(add(b, 0, 0.86, 0), [2, 0.14, 1.45], COL.light); box(add(b, 0, 0.95, 0), [1.7, 0.05, 1.15], hex("#2f5fd0"));
    for (const z of [-0.3, 0, 0.3]) box(add(b, -0.15, 0.99, z), [1.1, 0.02, 0.05], hex("#cfe0ff"), { glow: 1 });
    box(add(b, Math.sin(t * 2) * 0.6, 1.07, 0), [0.08, 0.1, 1.25], AMBER);
    cyl(add(b, -1.05, 1.2, -0.75), [0.12, 2, 0.12], COL.metal); cone(add(b, -0.8, 2.2, -0.55), [0.6, 0.4, 0.6], COL.light);
  } else if (i === 2) { // assembly gantry
    for (const x of [-1.15, 1.15]) box(add(b, x, 0.85, 0), [0.24, 2, 0.24], COL.metal);
    box(add(b, 0, 1.95, 0), [2.6, 0.28, 0.4], COL.light);
    const x = Math.sin(t * 2.2) * 0.75, d = 0.55 + 0.25 * Math.abs(Math.sin(t * 5));
    box(add(b, x, 1.72, 0), [0.45, 0.22, 0.5], AMBER); cyl(add(b, x, 1.62 - d / 2, 0), [0.12, d, 0.12], COL.dark); box(add(b, x, 1.55 - d, 0), [0.34, 0.14, 0.34], COL.light);
    box(add(b, 0, 0.22, 0), [1.8, 0.7, 1.1], COL.dark);
    if (on && Math.sin(t * 10) > 0.2) box(add(b, x, 0.66, 0.1), [0.16, 0.16, 0.16], AMBER, { glow: 1, yaw: t * 6 });
  } else if (i === 3) { // scanner arch
    for (const x of [-1, 1]) box(add(b, x, 0.85, 0), [0.42, 2, 0.9], COL.metal);
    box(add(b, 0, 2, 0), [2.45, 0.42, 0.9], COL.light); box(add(b, 0, 0.1, 0), [1.5, 0.35, 0.9], COL.dark);
    const y = on ? 0.35 + 1.3 * (0.5 + 0.5 * Math.sin(t * 2.4)) : 1.7;
    box(add(b, 0, y, 0), [1.55, 0.06, 0.75], on ? [0.36, 0.78, 1, 0.75] : COL.dark, { glow: 1 });
    cyl(add(b, 0, 2.36, 0), [0.4, 0.3, 0.4], on ? BLUE : COL.dark, { glow: on ? 1 : 0 });
  } else if (i === 4) { // test racks
    for (const [x, ht] of [[-0.75, 2.4], [0.35, 1.9]]) {
      box(add(b, x, ht / 2 - 0.12, 0), [0.9, ht, 0.9], COL.dark); box(add(b, x, ht - 0.05, 0), [1, 0.12, 1], COL.light);
      for (let r = 0; r < Math.floor(ht / 0.4); r++) for (let k = 0; k < 3; k++) {
        const lit = on && Math.sin(t * 6 + r * 2.1 + k * 1.3 + x * 5) > 0;
        box(add(b, x - 0.24 + k * 0.24, 0.15 + r * 0.38, 0.47), [0.13, 0.1, 0.04], lit ? GREEN : hex("#2c3a36"), { glow: 1 });
        box(add(b, x + 0.47, 0.15 + r * 0.38, -0.24 + k * 0.24), [0.04, 0.1, 0.13], lit ? BLUE : hex("#2a3442"), { glow: 1 });
      }
    }
  } else if (i === 5) { // launch pad
    cyl(b, [2.1, 0.28, 2.1], COL.dark); cyl(add(b, 0, 0.16, 0), [1.5, 0.08, 1.5], COL.edge);
    box(add(b, -1.05, 1.15, -0.2), [0.16, 2.3, 0.16], AMBER); box(add(b, -0.7, 1.8, -0.2), [0.6, 0.1, 0.1], AMBER);
    let lift = 0, k = 1, flame = false;
    if (rocket) { const r = rocket.t; if (r < 0.7) flame = r > 0.2; else if (r < 2.6) { lift = (r - 0.7) ** 2 * 5; flame = true; } else k = Math.max(0, Math.min(1, r - 3.2)); }
    if (k > 0) {
      const r = add(b, 0, lift, 0), tint = rocket && rocket.t < 2.6 ? hex(rocket.color) : COL.light;
      cyl(add(r, 0, 0.95 * k, 0), [0.72 * k, 1.35 * k, 0.72 * k], COL.light); cyl(add(r, 0, 1.05 * k, 0), [0.75 * k, 0.3 * k, 0.75 * k], tint); cone(add(r, 0, 1.95 * k, 0), [0.72 * k, 0.65 * k, 0.72 * k], tint);
      for (let f = 0; f < 4; f++) { const a = f * 1.5708; box(add(r, Math.cos(a) * 0.38 * k, 0.42 * k, Math.sin(a) * 0.38 * k), [0.28 * k, 0.5 * k, 0.09 * k], tint, { yaw: -a }); }
      if (flame) { const j = 0.8 + 0.3 * Math.sin(clock * 40); cone(add(r, 0, -0.05, 0), [0.5, -0.9 * j, 0.5], AMBER, { glow: 1 }); cone(add(r, 0, 0.05, 0), [0.28, -0.6 * j, 0.28], hex("#fff1c4"), { glow: 1 }); }
    }
  }
}
function queuePad() {
  const c = POINTS[0];
  box(add(c, 0, -0.38, 0), [3.6, 0.5, 3.6], hover && hover.station === 0 ? COL.edge : COL.plate);
}
function pieceShape(a) {
  const p = a.p, queued = a.station === 0 && !a.move;
  if (queued && a.slot > 5) return;
  let w = posOf(a), c = hex(lineColor(p.line));
  if (lineFilter && p.line !== lineFilter) c = mix(c, COL.plate, 0.78);
  else if (p.state === "queued") c = mix(c, COL.metal, 0.45);
  const s = (queued ? 0.9 : 0.82) * (0.3 + 0.7 * a.born);
  if (p.state === "work" && !a.move) w = add(w, 0, Math.abs(Math.sin(clock * 3 + a.slot)) * 0.14, 0);
  if (p.state === "bad") w = add(w, Math.sin(clock * 22) * (Math.sin(clock * 1.7) > 0.6 ? 0.05 : 0), 0, 0);
  if (!queued) box(add(w, 0, -0.55, 0), [1.1, 0.04, 1.1], [0, 0, 0, 0.3], { glow: 1 });
  box(w, [s, s * 0.82, s], c);
  box(add(w, 0, s * 0.43, 0), [s * 0.7, 0.05, s * 0.18], mix(c, [1, 1, 1, 1], 0.45), { glow: 1 });
  if (!a.move && (p.state === "you" || p.state === "bad")) {
    const col = p.state === "bad" ? RED : AMBER, k = (clock * 0.8 + a.slot * 0.3) % 1;
    cyl(add(w, 0, -0.5, 0), [1.2 + k * 1.3, 0.03, 1.2 + k * 1.3], [col[0], col[1], col[2], 0.4 * (1 - k)], { glow: 1 });
  }
  if (p.state === "bad") for (let i = 0; i < 4; i++) { const k = (clock * 0.6 + i / 4) % 1, z = 0.18 + k * 0.3; box(add(w, Math.sin(i * 9) * 0.25, 0.5 + k * 1.6, Math.cos(i * 5) * 0.25), [z, z, z], [0.55, 0.57, 0.62, 0.6 * (1 - k)], { yaw: i + clock }); }
  if (sel === p.id) cyl(add(w, 0, -0.52, 0), [1.55, 0.04, 1.55], [0.5, 0.65, 1, 0.5], { glow: 1 });
}
function gauge(c, rad, ht, level, color, mesh) {
  shape(mesh, add(c, 0, -0.1, 0), [rad * 1.25, 0.16, rad * 1.25], COL.edge);
  if (level !== null) { const lv = Math.max(0.04, level); shape(mesh, add(c, 0, ht * lv / 2, 0), [rad * 0.88, ht * lv, rad * 0.88], color); }
  shape(mesh, add(c, 0, ht / 2, 0), [rad, ht, rad], [0.6, 0.7, 0.85, 0.18]);
}
const lowest = (acct) => {
  const v = (acct.windows || []).map(w => w.remaining).filter(x => typeof x === "number");
  return v.length ? Math.max(0, Math.min(100, Math.min(...v))) / 100 : null;
};
const level = (v) => typeof v === "number" ? Math.max(0, Math.min(1, v)) : null;
function supplies() {
  data.quota.forEach((acct, i) => {
    const c = at(tankU(i), ROW), lv = lowest(acct);
    box(add(c, 0, -0.38, 0), [1.9, 0.3, 1.9], COL.plate);
    gauge(c, 1.5, 2.4, lv, lv !== null && lv < 0.25 ? AMBER : BLUE, CYL);
  });
  for (const m of MACH) {
    const c = at(m.u, ROW), v = level(data.machine[m.key]);
    box(add(c, 0, -0.38, 0), [1.9, 0.3, 1.9], COL.plate);
    gauge(c, 1.15, 2.3, v, v > 0.75 ? AMBER : hex("#8fa2ff"), CUBE);
  }
}
function render() {
  if (listMode || !data) return;
  gl.viewport(0, 0, canvas.width, canvas.height);
  gl.depthMask(true); gl.clearColor(...COL.floor); gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  gl.enable(gl.DEPTH_TEST); gl.disable(gl.BLEND);
  boundMesh = null; glass = [];
  gl.uniform3fv(L.R, R); gl.uniform3fv(L.U, U); gl.uniform3fv(L.F, F);
  gl.uniform2f(L.cen, cam.x, cam.y); gl.uniform2f(L.half_, W / 2, H / 2); gl.uniform1f(L.zoom, cam.z);
  const here = POINTS.map(() => []);
  for (const a of actors.values()) if (!a.move) here[a.station].push(a);
  floorGrid();
  for (let i = 0; i < 5; i++) {
    const a = POINTS[i], b = POINTS[i + 1], k = corner(a, b), running = here[i + 1].some(x => x.p.state === "work") || [...actors.values()].some(x => x.move);
    belt(i ? a : add(a, 1.4, 0, 0), k, running); belt(k, b, running);
  }
  queuePad();
  for (let i = 1; i < 6; i++) station(i, here[i]);
  actors.forEach(pieceShape);
  supplies();
  gl.enable(gl.BLEND); gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA); gl.depthMask(false);
  for (const g of glass) shape(...g);
  overlay(here);
}

// ── Labels and markers (HTML over the canvas) ─────────────────────────────
const nodes = new Map();
function node(key, cls, tag = "div") {
  let e = nodes.get(key);
  if (!e) { e = document.createElement(tag); if (tag === "button") e.type = "button"; over.appendChild(e); nodes.set(key, e); }
  if (e.className !== cls) e.className = cls;
  e.seen = true;
  return e;
}
const place = (e, p) => { const [x, y] = project(p); e.style.transform = `translate(${x}px,${y}px) translate(-50%,-50%)`; };
function label(key, cls, name, value, pos) {
  const e = node(key, cls), s = name + "\n" + value;
  if (e.s !== s) { e.s = s; replace(e, h("span", null, name), h("b", null, value)); }
  place(e, pos);
}
const left = (w) => typeof w.remaining === "number" ? `${Math.round(w.remaining)}%` : "–";
const pct = (v) => v === null ? "–" : Math.round(v * 100) + "%";
const MARK = { you: "!", bad: "✕", done: "✓" };
function overlay(here) {
  nodes.forEach(e => { e.seen = false; });
  const count = POINTS.map(() => 0);
  actors.forEach(a => count[a.station]++);
  POINTS.forEach((c, i) => label("s" + i, "fx-lbl", NAMES[i], String(count[i]), add(c, i ? 2.25 : 1.8, -0.5, i ? 2.25 : 1.8)));
  for (const a of actors.values()) {
    if (a.move || (a.station === 0 && a.slot > 5)) continue;
    const p = a.p;
    if (MARK[p.state]) {
      const e = node("p" + p.id, "fx-mk " + p.state, "button");
      if (e.textContent !== MARK[p.state]) e.textContent = MARK[p.state];
      e.dataset.piece = p.id; e.title = p.title; e.setAttribute("aria-label", `${p.title}: ${STATE_TEXT[p.state]}`);
      place(e, add(posOf(a), 0, 1.35 + (p.state === "done" ? 0 : Math.abs(Math.sin(clock * 3 + a.slot)) * 0.18), 0));
    } else if (p.state === "work") {
      place(node("w" + p.id, "fx-ring"), add(posOf(a), 0, 1.1, 0));
    }
  }
  data.quota.forEach((acct, i) => {
    const lv = lowest(acct);
    label("t" + i, "fx-lbl small" + (lv !== null && lv < 0.25 ? " warn" : ""), acct.name || "Account", pct(lv), add(at(tankU(i), ROW), 0.8, -0.6, 0.8));
  });
  for (const m of MACH) {
    const v = level(data.machine[m.key]);
    label("m" + m.key, "fx-lbl small" + (v > 0.75 ? " warn" : ""), m.name, pct(v), add(at(m.u, ROW), 0.65, -0.6, 0.65));
  }
  nodes.forEach((e, k) => { if (!e.seen) { e.remove(); nodes.delete(k); } });
  if (hover && !drag) {
    const [x, y] = project(hover.at);
    tip.hidden = false;
    if (tip.s !== hover.key) { tip.s = hover.key; replace(tip, h("b", null, hover.title), hover.lines.map(l => h("span", null, l))); }
    tip.style.transform = `translate(${x}px,${y}px) translate(-50%,-100%)`;
  } else tip.hidden = true;
}

// ── Mouse: hover, click, drag, zoom ───────────────────────────────────────
let drag = null, hover = null;
function hit(x, y) {
  if (!data) return null;
  const near = (p, r) => { const [a, b] = project(p); return Math.hypot(a - x, b - y) < r * cam.z; };
  const found = (key, pos, title, lines, extra) => ({ key: key + title + lines.join(), at: pos, title, lines, ...extra });
  for (const a of actors.values()) {
    if (a.station === 0 && a.slot > 5) continue;
    if (near(posOf(a), 0.75)) return found("p", add(posOf(a), 0, 2, 0), a.p.title, [`${lineName(a.p.line)} · ${STATE_TEXT[a.p.state] || a.p.state}`], { piece: a.p.id });
  }
  for (let i = 0; i < data.quota.length; i++) {
    const acct = data.quota[i], c = at(tankU(i), ROW);
    if (near(add(c, 0, 1.2, 0), 1.3)) {
      return found("t" + i, add(c, 0, 3.2, 0), acct.name || "Account", (acct.windows || []).map(w => {
        const reset = Date.parse(w.resetsAt);
        return `${w.label}: ${left(w)} left` + (reset ? ` · resets ${new Date(reset).toLocaleString("en", { weekday: "short", hour: "2-digit", minute: "2-digit" })}` : "");
      }));
    }
  }
  for (const m of MACH) {
    const c = at(m.u, ROW), v = level(data.machine[m.key]);
    if (near(add(c, 0, 1.1, 0), 1.1)) return found("m", add(c, 0, 3.1, 0), m.name, [v === null ? "Not available" : `${pct(v)} used`]);
  }
  for (let i = 0; i < 6; i++) {
    const c = POINTS[i];
    if (near(add(c, -0.4, 0.8, -0.4), i ? 1.8 : 2)) {
      const titles = [...actors.values()].filter(a => a.station === i).map(a => a.p.title);
      return found("s", add(c, i ? -0.75 : 0, 3.3, i ? -0.75 : 0), NAMES[i], titles.length ? titles.slice(0, 8) : ["Empty"], { station: i });
    }
  }
  return null;
}
const xy = (e) => { const r = canvas.getBoundingClientRect(); return [e.clientX - r.left, e.clientY - r.top]; };
canvas.addEventListener("pointerdown", (e) => {
  const [x, y] = xy(e);
  drag = { x, y, cx: cam.x, cy: cam.y, moved: false };
  canvas.setPointerCapture(e.pointerId);
});
canvas.addEventListener("pointermove", (e) => {
  const [x, y] = xy(e);
  if (drag) {
    const dx = x - drag.x, dy = y - drag.y;
    if (Math.hypot(dx, dy) > 4) drag.moved = true;
    if (!drag.moved) return;
    userMoved = true; cam.x = drag.cx - dx / cam.z; cam.y = drag.cy + dy / cam.z; canvas.style.cursor = "grabbing";
  } else {
    const was = hover && hover.key;
    hover = hit(x, y);
    canvas.style.cursor = hover && hover.piece ? "pointer" : "grab";
    if (was === (hover && hover.key)) return;
  }
  draw();
});
canvas.addEventListener("pointerup", (e) => {
  const clicked = drag && !drag.moved;
  drag = null; canvas.style.cursor = "grab";
  if (!clicked) return;
  const target = hit(...xy(e));
  if (target && target.piece) return select(target.piece);
  if (target && target.station !== undefined) {
    const here = [...actors.values()].filter(a => a.station === target.station);
    const first = here.find(a => a.p.state === "you" || a.p.state === "bad") || here[0];
    if (first) return select(first.p.id);
  }
  sel = null; update();
});
canvas.addEventListener("pointercancel", () => { drag = null; });
canvas.addEventListener("pointerleave", () => { if (hover) { hover = null; draw(); } });
canvas.addEventListener("wheel", (e) => {
  e.preventDefault();
  const [x, y] = xy(e);
  zoomAt(Math.exp(-e.deltaY * (e.ctrlKey ? 0.01 : 0.0015)), x, y);
}, { passive: false });
over.addEventListener("click", (e) => { const m = e.target.closest("[data-piece]"); if (m) select(m.dataset.piece); });

// ── Loop: 30 fps while something on the floor is alive, else on demand ────
const still = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : { matches: false };
let raf = 0, last = 0;
const alive = () => rocket || [...actors.values()].some(a => a.move || a.born < 1 || (!still.matches && (a.p.state === "work" || a.p.state === "you" || a.p.state === "bad")));
function frame(now) {
  raf = 0;
  if (!visible() || listMode) return;
  if (now - last >= 32) {
    const dt = Math.min(0.1, (now - last) / 1000);
    last = now; clock += dt;
    for (const a of actors.values()) {
      a.born = Math.min(1, a.born + dt * 2);
      if (a.move) { a.move.k += dt / a.move.secs; if (a.move.k >= 1) a.move = null; }
    }
    if (rocket && (rocket.t += dt) > 4.2) rocket = null;
    render();
  }
  if (alive()) raf = requestAnimationFrame(frame);
}
function wake() { if (!raf && !listMode && visible() && alive()) { last = performance.now(); raf = requestAnimationFrame(frame); } draw(); }
function stopLoop() { cancelAnimationFrame(raf); raf = 0; }
function draw() { if (floorStarted && visible() && !listMode) render(); }

function resize() {
  if (!stage.clientWidth || !stage.clientHeight) return;
  const d = Math.min(window.devicePixelRatio || 1, 2);
  const w = stage.clientWidth, h2 = stage.clientHeight, pw = Math.round(w * d), ph = Math.round(h2 * d);
  if (w !== W || h2 !== H || canvas.width !== pw || canvas.height !== ph) {
    W = w; H = h2; canvas.width = pw; canvas.height = ph;
    if (!userMoved) fit();
  }
  draw();
}
function toList() {
  listMode = true;
  stopLoop();
  for (const e of [canvas, over, tip, zoomBar]) e.remove();
  stage.prepend(h("div", { class: "fx-list" }));
  sigs.delete("list");
}
function startFloor() {
  if (floorStarted) return;
  floorStarted = true;
  paintPalette();
  let ok = false;
  try { ok = initGL(); } catch (e) { console.warn("factory: WebGL failed", e); }
  if (!ok) return toList();
  canvas.addEventListener("webglcontextlost", (e) => { e.preventDefault(); toList(); update(); });
  if (window.ResizeObserver) new ResizeObserver(resize).observe(stage);
  else window.addEventListener("resize", resize);
}
function updateList() {
  const shown = floorPieces().filter(p => !lineFilter || p.line === lineFilter);
  const value = [shown.map(p => [p.id, p.title, p.state, p.station]), data.quota, data.machine, sel];
  if (!changed("list", value)) return;
  const el = stage.querySelector(".fx-list");
  replace(el,
    STATIONS.map((s, i) => {
      const here = shown.filter(p => stationOf(p) === i);
      return here.length ? [h("h3", null, `${NAMES[i]} · ${here.length}`), here.map(pieceRow)] : null;
    }),
    data.quota.length ? [h("h3", null, "Quota left"), data.quota.map(a => h("div", null, `${a.name || "Account"}: ` + (a.windows || []).map(w => `${w.label} ${left(w)}`).join(" · ")))] : null,
    h("h3", null, "Machine"), h("div", null, MACH.map(m => `${m.name} ${pct(level(data.machine[m.key]))}`).join(" · ")));
}
function updateFloor() {
  if (listMode) return updateList();
  if (!floorStarted) return;
  if (tankCount !== data.quota.length) { tankCount = data.quota.length; if (!userMoved) fit(); }
  syncActors();
  resize();
  wake();
}

applyArea();
poll();
})();
