// Add-ons: what's installed, their links in the sidebar, and their pages in frames.
//
// An add-on's page lives at its own address (https://<id>.apps.<domain>), so the browser keeps
// it away from the dashboard. Its frame sits beside #main instead of inside it: leaving the
// Navidrome page only hides the frame, and the music plays on.

import { $, api, h, icon } from "./core.js";
import { vault } from "./vault.js";

const BUSY = new Set(["installing", "starting"]);

export const addons = {
  list: [],
  memoryLimits: true,
  /** Null while unknown, then whether the add-on manager answers. */
  available: null,
  error: "",
  listeners: new Set(),
  timer: null,
  get(id) { return this.list.find((a) => a.id === id) || null; },
  /** Reads the list again, and keeps reading while something is installing or starting. */
  async refresh() {
    clearTimeout(this.timer);
    try {
      const r = await api("GET", "/api/addons");
      this.list = r.addons;
      this.memoryLimits = r.memory_limits;
      this.available = true;
    } catch (e) {
      if (e.status === 0) return; // the heartbeat deals with a missing Sidecar
      this.list = [];
      this.available = false;
      this.error = e.message;
    }
    dropFrames();
    for (const fn of this.listeners) fn();
    clearTimeout(this.timer);
    if (this.list.some((a) => BUSY.has(a.state))) this.timer = setTimeout(() => this.refresh(), 2000);
  },
};

export const isInstalled = (a) => a.state !== "available" && !(a.state === "installing");
const canShow = (a) => a && a.state === "running" && (vault.state !== "locked" || a.keep_running);

// The manager hears about the vault a moment after this page does: look again shortly.
vault.listeners.add(() => {
  dropFrames();
  addons.refresh();
  setTimeout(() => addons.refresh(), 1500);
  setTimeout(() => addons.refresh(), 6000);
});

/** Links to installed add-ons, below "Add-ons" in the sidebar. */
export function renderAddonLinks() {
  $("#addon-links").replaceChildren(...addons.list.filter(isInstalled).map((a) =>
    h("a", { href: `#/addon/${a.id}`, "data-route": `addon/${a.id}` }, icon(a.icon, "sc-icon--md"), h("span", { class: "sidebar-label" }, a.name))));
}

// ---- frames

const frames = new Map(); // id -> element

// The vault can lock by itself while a frame shows what was in it: notice, and close it.
setInterval(() => { if (frames.size) vault.refresh().catch(() => {}); }, 10000);

/** Shows an add-on's page, opening it the first time. */
export function showFrame(a) {
  let el = frames.get(a.id);
  if (!el) {
    el = h("iframe", {
      class: "addon-frame", src: a.url, title: a.name,
      // Its own origin already separates it. The sandbox also stops it from navigating the
      // dashboard away.
      sandbox: "allow-scripts allow-same-origin allow-forms allow-popups allow-downloads",
      allow: "autoplay; fullscreen", referrerpolicy: "no-referrer",
    });
    frames.set(a.id, el);
    $("#addon-frames").append(el);
  }
  for (const [id, f] of frames) f.hidden = id !== a.id;
  document.body.classList.add("addon-open");
}

export function hideFrames() {
  document.body.classList.remove("addon-open");
  for (const f of frames.values()) f.hidden = true;
}

/** Closes frames of add-ons that stopped, were removed or are locked. */
export function dropFrames(all = false) {
  for (const [id, f] of frames) {
    if (!all && canShow(addons.get(id))) continue;
    if (!f.hidden) document.body.classList.remove("addon-open");
    f.remove();
    frames.delete(id);
  }
}
