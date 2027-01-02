// Runs ui/factory.js against a minimal DOM and WebGL stub, then checks the
// title and legend over the floor. Started by `cargo test` (src/factory.rs).
"use strict";
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const all = [];
class El {
  constructor(tag) {
    Object.assign(this, { tag, children: [], attrs: {}, dataset: {}, className: "", hidden: false, own: "" });
    this.style = { setProperty: (k, v) => { this.style[k] = v; } };
    this.classList = { add() {}, remove() {}, toggle() {} };
    all.push(this);
  }
  append(...kids) { for (const k of kids) { if (k instanceof El) k.parent = this; this.children.push(k); } }
  prepend(...kids) { this.append(...kids); }
  appendChild(k) { this.append(k); return k; }
  after() {}
  replaceChildren(...kids) { this.children = []; this.own = ""; this.append(...kids); }
  remove() { if (this.parent) this.parent.children = this.parent.children.filter(c => c !== this); }
  setAttribute(k, v) { this.attrs[k] = v; }
  getAttribute(k) { return this.attrs[k]; }
  addEventListener() {}
  contains() { return false; }
  querySelector() { return new El("div"); }
  querySelectorAll() { return []; }
  set textContent(v) { this.children = []; this.own = String(v); }
  get textContent() { return this.own + this.children.map(c => c instanceof El ? c.textContent : c).join(""); }
  getContext() {
    return new Proxy({}, { get: (_, k) => k === "getShaderParameter" ? () => true : () => 0 });
  }
}

const lines = ["alpha-line", "beta"];
const state = { available: true, lines, pieces: [], questions: [], quota: [], machine: {} };
const root = new El("div");
const sandbox = {
  console,
  document: {
    createElement: (tag) => new El(tag),
    querySelector: () => root,
    addEventListener() {},
    documentElement: { dataset: {} },
    body: new El("body"),
    activeElement: null,
    hidden: false,
  },
  window: {},
  localStorage: { getItem: () => "factory", setItem() {} },
  MutationObserver: class { observe() {} },
  fetch: async () => ({ ok: true, json: async () => state }),
  setTimeout: () => 0,
  clearTimeout() {},
  requestAnimationFrame: () => 0,
  cancelAnimationFrame() {},
};
sandbox.root = root;
vm.runInNewContext(fs.readFileSync(path.join(__dirname, "../ui/factory.js"), "utf8"), sandbox);

setImmediate(() => {
  const legend = all.find(e => e.className === "fx-legend");
  const [title, list] = legend.children;
  const rows = () => list.children.map(li => [li.textContent, li.className]);
  // The sidebar button of a line: the latest one built with that name.
  const choose = (name) => all.filter(e => e.tag === "button" && e.className.startsWith("proj") && e.attrs.title === name).pop().onclick();
  const markColor = (el) => el.children[0].style["--mark"];

  assert.strictEqual(legend.hidden, false);
  assert.strictEqual(title.textContent, "All lines");
  assert.deepStrictEqual(rows(), [["ALalpha-line", ""], ["BEbeta", ""]]);
  const sideMark = all.find(e => e.className === "fx-mark" && e.textContent === "BE");
  assert.strictEqual(markColor(list.children[1]), sideMark.style["--mark"]);
  assert.notStrictEqual(markColor(list.children[0]), markColor(list.children[1]));

  choose("beta");
  assert.strictEqual(title.textContent, "beta");
  assert.deepStrictEqual(rows(), [["ALalpha-line", "off"], ["BEbeta", "on"]]);

  choose("All lines");
  assert.strictEqual(title.textContent, "All lines");
  assert.deepStrictEqual(rows().map(r => r[1]), ["", ""]);
  console.log("ok");
});
