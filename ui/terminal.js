// A session's real terminal, streamed from herdr or tmux and drawn on the GPU by xterm.js (see vendor/).
import { auth, h, icon } from "./base.js";

const FONT = 12;
const HISTORY = 5000; // lines
const THEME = { background: "#131417", foreground: "#e6e6e6", cursor: "#e6e6e6", cursorAccent: "#131417", selectionBackground: "#3f5f8a",
  black: "#1d1f21", red: "#f2777a", green: "#7bc86c", yellow: "#e8b84a", blue: "#6ba7f0", magenta: "#c792ea", cyan: "#5cc8c8", white: "#d6d6d6",
  brightBlack: "#7d8088", brightRed: "#ff9a9a", brightGreen: "#9be08c", brightYellow: "#ffd479", brightBlue: "#93c1ff", brightMagenta: "#ddb3ff", brightCyan: "#86e1e1", brightWhite: "#ffffff" };

// Fetched with the first terminal, so that the page itself stays light.
let loaded = null;
const load = () => (loaded ??= Promise.all([import("./vendor/xterm.js"), import("./vendor/xterm-webgl.js")]).then(([x, w]) => ({ Terminal: x.Terminal, WebglAddon: w.WebglAddon })));

// xterm.js adds <style> elements, which the content policy forbids. A stylesheet made by a script is allowed, so it gets those instead.
const create = document.createElement.bind(document);
document.createElement = (name, ...more) => {
  if (name !== "style") return create(name, ...more);
  const sheet = new CSSStyleSheet();
  document.adoptedStyleSheets.push(sheet);
  const el = create("template");
  Object.defineProperty(el, "textContent", { set: (css) => sheet.replaceSync(css) });
  el.remove = () => { document.adoptedStyleSheets = document.adoptedStyleSheets.filter((s) => s !== sheet); Element.prototype.remove.call(el); };
  return el;
};

// The same for the style attribute, which it uses for colours when it draws without the GPU.
const setAttribute = Element.prototype.setAttribute;
Element.prototype.setAttribute = function (name, value) {
  if (name === "style") this.style.cssText = value;
  else setAttribute.call(this, name, value);
};

/** The multiplexer already answers what a program asks its terminal. A second answer would be typed into the agent. */
function keepSilent(t) {
  const yes = () => true;
  for (const id of [{ final: "c" }, { prefix: ">", final: "c" }, { prefix: "=", final: "c" }, { final: "n" }, { prefix: "?", final: "n" }, { intermediates: "$", final: "p" }, { prefix: "?", intermediates: "$", final: "p" }, { prefix: ">", final: "q" }, { final: "t" }]) t.parser.registerCsiHandler(id, yes);
  for (const id of [{ intermediates: "$", final: "q" }, { intermediates: "+", final: "q" }]) t.parser.registerDcsHandler(id, yes);
  for (const n of [4, 10, 11, 12]) t.parser.registerOscHandler(n, (d) => d.includes("?"));
}

const GPU_LIMIT = 14; // browsers take a context away from the oldest once there are about 16
const onGpu = new Set();
const encoder = new TextEncoder();

/** One live terminal. `el` stays the same element, so put it somewhere that is not redrawn. */
export class Live {
  /** `keys(event)` may take a key before the agent gets it, by returning true. */
  constructor(session, { keys = () => false, toast = () => {} } = {}) {
    Object.assign(this, { session, keys, toast, locked: null, gone: false });
    this.screen = h("div", { className: "screen" });
    this.bar = h("div", { className: "lock", hidden: true });
    this.end = h("div", { className: "over", hidden: true });
    this.el = h("div", { className: "term" }, this.screen, this.bar, this.end);
    this.start();
  }

  async start() {
    const { Terminal, WebglAddon } = await load().catch(() => ({}));
    if (this.gone) return;
    if (!Terminal) return this.over("The terminal could not be loaded. Reload the page.");
    const t = (this.t = new Terminal({ fontSize: FONT, fontFamily: "ui-monospace, Menlo, Consolas, 'DejaVu Sans Mono', monospace", theme: THEME, scrollback: HISTORY, cursorBlink: false, allowProposedApi: true, macOptionClickForcesSelection: true }));
    keepSilent(t);
    t.open(this.screen);
    t.onData((d) => this.type(encoder.encode(d)));
    t.onBinary((d) => this.type(Uint8Array.from(d, (c) => c.charCodeAt(0))));
    t.attachCustomKeyEventHandler((e) => {
      if (this.keys(e)) { e.preventDefault(); return false; }
      if (e.key !== "Enter" || !e.shiftKey || e.metaKey || e.ctrlKey || e.altKey) return true;
      if (e.type === "keydown") this.type(encoder.encode("\x1b\r")); // a new line in the prompt, as terminals set up for agents send it
      e.preventDefault();
      return false;
    });
    // herdr keeps the earlier lines itself (`history` is false). tmux sent them along, and then this has something to scroll.
    t.attachCustomWheelEventHandler((e) => {
      if (t.modes.mouseTrackingMode !== "none" || (this.history && t.buffer.active.baseY > 0)) return true;
      this.wheel = (this.wheel || 0) + e.deltaY / (e.deltaMode ? 1 / 3 : 16);
      const lines = Math.trunc(this.wheel);
      this.wheel -= lines;
      if (lines) this.ask({ scroll: lines });
      return false;
    });
    this.watch = new ResizeObserver(() => { clearTimeout(this.later); this.later = setTimeout(() => this.fit(), 120); }); // not at each step while a panel slides
    this.watch.observe(this.el);
    if (this.wants) t.focus();
    // Terminals that are scrolled out of view give up their place on the GPU.
    this.look = new IntersectionObserver((seen) => {
      this.seen = seen.at(-1).isIntersecting;
      if (!this.seen) return this.free?.();
      if (!this.free) this.gpu(WebglAddon);
      if (this.ws) this.fit();
      else this.settled(() => this.connect());
    });
    this.look.observe(this.el);
  }

  /** Draws on the GPU. Without it, xterm.js draws with ordinary elements: slower, but fine for a few. */
  gpu(WebglAddon) {
    if (onGpu.size >= GPU_LIMIT) return;
    const addon = new WebglAddon();
    const free = () => {
      onGpu.delete(this);
      this.free = this.unit = null;
      // Otherwise the browser counts it until it happens to clean up.
      for (const c of this.screen.querySelectorAll("canvas")) c.getContext("webgl2")?.getExtension("WEBGL_lose_context")?.loseContext();
      addon.dispose();
    };
    try { this.t.loadAddon(addon); } catch { return; } // no WebGL here
    onGpu.add(this);
    this.free = free;
    this.unit = null;
    addon.onContextLoss(() => { free(); if (!this.gone && !this.retried) { this.retried = true; this.gpu(WebglAddon); } this.fit(); });
  }

  /** The size of one character at the usual font size. It differs a little between the two ways of drawing. */
  cell() {
    if (!this.unit) {
      const s = this.screen.querySelector(".xterm-screen");
      const scale = FONT / this.t.options.fontSize;
      this.unit = { w: (s.clientWidth / this.t.cols) * scale, h: (s.clientHeight / this.t.rows) * scale };
    }
    return this.unit;
  }
  room() { return { w: this.screen.clientWidth - 12, h: this.screen.clientHeight - 8 }; }
  want() {
    const { w, h } = this.cell(), room = this.room();
    return [Math.max(20, Math.floor(room.w / w)), Math.max(5, Math.floor(room.h / h))];
  }

  /** Waits until a panel that is sliding has stopped, since each size the agent is given makes it draw everything again. */
  settled(then, size = "", still = 0) {
    if (this.gone || this.ws) return;
    const now = this.screen.clientWidth + "x" + this.screen.clientHeight;
    if (still === 4) then();
    else requestAnimationFrame(() => this.settled(then, now, now === size ? still + 1 : 0));
  }

  connect() {
    if (this.gone || !this.screen.clientWidth) { this.later = setTimeout(() => !this.gone && this.connect(), 100); return; } // not on screen yet
    const [cols, rows] = (this.asked = this.want());
    const ws = (this.ws = new WebSocket(`ws://${location.host}/api/v1/sessions/${encodeURIComponent(this.session)}/terminal?cols=${cols}&rows=${rows}`, ["switchboard", "token." + auth.Authorization.slice(7)]));
    ws.binaryType = "arraybuffer";
    ws.onmessage = ({ data }) => (typeof data === "string" ? this.told(JSON.parse(data)) : this.t.write(new Uint8Array(data)));
    ws.onclose = () => { if (!this.gone && this.ws === ws && !this.why) this.over("Disconnected."); };
    this.why = "";
    this.end.hidden = true;
  }

  told(m) {
    if ("history" in m) this.t.options.scrollback = (this.history = m.history) ? HISTORY : 0;
    if (m.size) this.resize(...m.size);
    if ("locked" in m) this.lock(m.locked);
    if (m.closed) this.over((this.why = m.closed));
  }

  /** Takes the size that the real terminal has. If that is not what fits here, the text gets smaller instead. */
  resize(cols, rows) {
    const { w, h } = this.cell(), room = this.room();
    const scale = Math.min(1, room.w / (cols * w), room.h / (rows * h));
    this.t.options.fontSize = scale < 1 ? Math.max(5, Math.floor(FONT * scale * 4) / 4) : FONT;
    const changed = cols !== this.t.cols || rows !== this.t.rows;
    this.t.resize(cols, rows);
    // herdr draws everything again at a new size. What was there has just been wrapped anew and partly put aside as
    // history, and the wheel would reach only those few cut lines.
    if (changed && !this.history) this.t.reset();
  }

  fit() {
    if (this.gone || !this.ws || !this.seen || !this.screen.clientWidth) return;
    const want = this.want();
    if (want.join() !== this.asked?.join()) this.ask({ resize: (this.asked = want) });
    this.resize(this.t.cols, this.t.rows);
  }

  ask(m) { if (this.ws?.readyState === 1) this.ws.send(JSON.stringify(m)); }

  /** The daemon refuses keys while a request is open. This only says so. */
  type(bytes) {
    if (this.locked) { this.bar.classList.remove("nudge"); void this.bar.offsetWidth; this.bar.classList.add("nudge"); return; }
    if (this.ws?.readyState === 1) this.ws.send(bytes);
  }

  lock(ids) {
    this.locked = ids;
    this.bar.hidden = !ids;
    this.el.classList.toggle("locked", !!ids);
    if (ids) this.bar.replaceChildren(icon("shield"), h("span", { className: "grow" }, "Typing is paused, so that no key answers the request by accident."),
      h("button", { title: "Lets you type in the terminal until this request is answered", disabled: !ids.length, onclick: () => { for (const id of ids) this.ask({ unlock: id }); this.focus(); } }, "Answer here"));
  }

  over(why) {
    if (this.gone) return;
    this.end.hidden = false;
    this.end.replaceChildren(h("span", {}, why), h("button", { onclick: () => { this.t?.reset(); this.connect(); this.focus(); } }, "Reconnect"));
  }

  focus() { this.wants = true; this.t?.focus(); }
  hasFocus() { return this.el.contains(document.activeElement); }

  dispose() {
    this.gone = true;
    clearTimeout(this.later);
    this.watch?.disconnect();
    this.look?.disconnect();
    this.ws?.close();
    this.free?.();
    this.t?.dispose();
    this.el.remove();
  }
}
