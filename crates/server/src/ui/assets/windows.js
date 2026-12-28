"use strict";

// Windows over the sky (specs/memory-sky.md, R-006). Each one has a key, so opening the same thing
// twice brings its window to the front. A window owns its data: `load` fetches it, `view` draws it,
// and it is drawn again only when the data differs, so selected text and scroll positions stay.

const MAX_WINDOWS = 6;
const NARROW = matchMedia("(max-width: 720px)");
const openWindows = new Map();
let topLayer = 10;

// `spec`: key, title, view(win), and optionally load(), note, width, height, left (opens at the left
// edge) and onClose.
function openWindow(spec) {
  const old = openWindows.get(spec.key);
  if (old) {
    toFront(old);
    return old;
  }
  if (openWindows.size >= MAX_WINDOWS) closeWindow([...openWindows.values()].sort((a, b) => a.layer - b.layer)[0]);
  const win = { ...spec, data: null, seen: null, ui: spec.ui || {} };
  win.heading = h("h2", {}, spec.title);
  win.sub = h("p", { class: "window-note" }, spec.note);
  win.body = h("div", { class: "window-body" });
  const bar = h("header", { class: "window-head" }, h("div", { class: "window-title" }, win.heading, win.sub),
    h("button", { class: "ds-btn ds-btn-sm ds-btn-ghost", onclick: () => closeWindow(win) }, "Close"));
  win.el = h("section", { class: "window glass", role: "dialog", "aria-label": spec.title, tabindex: "-1" }, bar, win.body);
  place(win);
  win.el.addEventListener("pointerdown", () => toFront(win));
  movable(win, bar);
  openWindows.set(win.key, win);
  document.getElementById("windows").append(win.el);
  toFront(win);
  if (!win.keepFocus) win.el.focus({ preventScroll: true });
  drawWindow(win);
  if (win.load) loadWindow(win);
  windowsChanged();
  return win;
}

// New windows line up from the right edge, then start again a little lower.
function place(win) {
  const wide = Math.min(win.width || 380, innerWidth - 24);
  // Down to the dock, so asking stays possible while windows are open.
  const dock = document.getElementById("dock").getBoundingClientRect();
  const high = Math.max(220, Math.min(win.height || 460, dock.top - 88));
  win.el.style.width = `${wide}px`;
  win.full = win.fitted = high;
  win.el.style.height = `${high}px`;
  const taken = [...openWindows.values()].filter((other) => !other.left).map((other) => other.el.getBoundingClientRect());
  let left = innerWidth - wide - 20;
  for (const box of taken) if (left < box.right && box.top < 84 + high) left = Math.min(left, box.left - wide - 12);
  const step = taken.length % 5;
  if (win.left || left < 12) left = win.left ? 20 : Math.max(12, innerWidth - wide - 20 - step * 34);
  win.el.style.left = `${left}px`;
  win.el.style.top = `${win.left ? 92 : 76 + (left === innerWidth - wide - 20 ? 0 : step * 14)}px`;
}

function movable(win, bar) {
  bar.addEventListener("pointerdown", (down) => {
    if (NARROW.matches || down.button !== 0 || down.target.closest("button, input, h2, a")) return;
    bar.setPointerCapture(down.pointerId);
    const box = win.el.getBoundingClientRect();
    const move = (event) => putAt(win, box.left + event.clientX - down.clientX, box.top + event.clientY - down.clientY);
    const stop = () => { bar.removeEventListener("pointermove", move); windowsChanged(); };
    bar.addEventListener("pointermove", move);
    bar.addEventListener("pointerup", stop, { once: true });
    bar.addEventListener("pointercancel", stop, { once: true });
  });
}

// The title bar always stays within reach.
function putAt(win, left, top) {
  win.el.style.left = `${Math.max(90 - win.el.offsetWidth, Math.min(left, innerWidth - 90))}px`;
  win.el.style.top = `${Math.max(0, Math.min(top, innerHeight - 56))}px`;
}

addEventListener("resize", () => {
  for (const win of openWindows.values()) {
    const { left, top } = win.el.style;
    putAt(win, Math.min(parseFloat(left), Math.max(12, innerWidth - win.el.offsetWidth - 12)), parseFloat(top));
  }
  windowsChanged();
});

function toFront(win) {
  if (win.layer === topLayer) return;
  win.layer = ++topLayer;
  win.el.style.zIndex = win.layer;
  for (const other of openWindows.values()) other.el.toggleAttribute("data-front", other === win);
}

const frontWindow = () => [...openWindows.values()].sort((a, b) => b.layer - a.layer)[0] || null;

function closeWindow(win) {
  if (!win || openWindows.get(win.key) !== win) return;
  openWindows.delete(win.key);
  win.el.remove();
  win.onClose?.();
  const next = frontWindow();
  if (next) { toFront(next); next.el.toggleAttribute("data-front", true); }
  windowsChanged();
}

function closeWindows(keep = () => false) {
  for (const win of [...openWindows.values()]) if (!keep(win)) closeWindow(win);
}

// Draws a window from the data it has. Scroll positions and the field being typed in stay.
function drawWindow(win) {
  const { scrollTop } = win.body;
  const active = win.body.contains(document.activeElement) ? document.activeElement : null;
  const [id, from, until] = [active?.id, active?.selectionStart, active?.selectionEnd];
  let shown;
  try {
    shown = win.failed ? empty("This could not be loaded", win.failed) : win.load && win.data === null ? loading() : win.view(win);
  } catch (error) {
    // Never an empty window: say so, and keep the reason for whoever looks into it.
    console.error(error);
    shown = empty("This could not be shown", "Something in it is not as this page expects. Please report it.");
  }
  win.body.replaceChildren(shown);
  win.body.scrollTop = scrollTop;
  if (!(win.load && win.data === null)) fitWindow(win);
  if (id) {
    const field = document.getElementById(id);
    field?.focus({ preventScroll: true });
    if (field && typeof from === "number") try { field.setSelectionRange(from, until); } catch { /* not a text field */ }
  }
}

// A window is as low as its content needs, until the person gives it a size.
function fitWindow(win) {
  if (win.el.offsetHeight !== win.fitted) return;
  win.el.style.height = `${win.full}px`;
  const spare = win.body.clientHeight - (win.body.firstElementChild?.offsetHeight || 0) - 24;
  if (spare > 0) win.el.style.height = `${Math.max(180, win.full - Math.floor(spare))}px`;
  win.fitted = win.el.offsetHeight;
}

function nameWindow(win, title, note) {
  if (win.heading.textContent !== title) { win.heading.textContent = title; win.el.setAttribute("aria-label", title); }
  if (win.sub.textContent !== (note || "")) win.sub.textContent = note || "";
}

// Fetches a window's data. The newest request wins when two overlap.
function loadWindow(win) {
  if (!win.load) return Promise.resolve();
  const turn = win.turn = (win.turn || 0) + 1;
  return win.load(win).then((data) => {
    if (win.turn !== turn || openWindows.get(win.key) !== win) return;
    const seen = JSON.stringify(data);
    if (seen === win.seen && !win.failed) return;
    win.data = data;
    win.seen = seen;
    win.failed = null;
    drawWindow(win);
  }, (error) => {
    if (win.turn !== turn || openWindows.get(win.key) !== win) return;
    if (win.data === null) { win.failed = error.message; drawWindow(win); }
    return guarded(() => Promise.reject(error), { quiet: true });
  });
}

const loadWindows = () => Promise.all([...openWindows.values()].map(loadWindow));

const redraw = (key) => { const win = openWindows.get(key); if (win) drawWindow(win); };

// A modal form on the native <dialog>: a backdrop, focus kept inside, Esc closes it. Each field has
// a label, a hint and a check; `onSubmit` gets the trimmed values once every check passes.
function openDialog({ title, intro, fields, submit, onSubmit }) {
  const inputs = fields.map((field) => h("input", {
    class: "ds-input", id: `dialog-${field.name}`, placeholder: field.placeholder, autocomplete: "off", spellcheck: "false",
  }));
  // A field that follows another is filled from it until the person types there.
  for (const [i, field] of fields.entries()) {
    const source = field.follows && inputs[fields.findIndex((other) => other.name === field.follows)];
    if (!source) continue;
    let typed = false;
    inputs[i].addEventListener("input", () => { typed = inputs[i].value !== ""; });
    source.addEventListener("input", () => { if (!typed) inputs[i].value = field.derive(source.value); });
  }
  const error = h("p", { class: "ds-error dialog-error", role: "alert" });
  const close = () => dialog.close();
  const send = () => {
    const values = inputs.map((input) => input.value.trim());
    for (const [i, field] of fields.entries()) {
      if (!field.check.test(values[i])) {
        error.textContent = field.problem;
        inputs[i].focus();
        return;
      }
    }
    close();
    onSubmit(...values);
  };
  const dialog = h("dialog", { class: "dialog", "aria-labelledby": "dialog-title" },
    h("h2", { id: "dialog-title", class: "dialog-title" }, title),
    intro && h("p", { class: "dialog-intro" }, intro),
    fields.map((field, i) => h("label", { class: "dialog-field", for: `dialog-${field.name}` },
      h("span", { class: "ds-label" }, field.label), inputs[i],
      h("span", { class: "ds-hint" }, field.hint))),
    error,
    h("div", { class: "dialog-actions" },
      h("button", { class: "ds-btn", onclick: close }, "Cancel"),
      h("button", { class: "ds-btn ds-btn-primary", onclick: send }, submit)));
  // Enter on a button presses that button, so Cancel stays Cancel.
  dialog.addEventListener("keydown", (event) => { if (event.key === "Enter" && event.target.tagName !== "BUTTON") { event.preventDefault(); send(); } });
  dialog.addEventListener("close", () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  inputs[0]?.focus();
}
