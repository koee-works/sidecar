// Display preferences (palette, light/dark, density, sidebar), saved on the Sidecar.

import { api } from "./core.js";

/** Display theme: palette (from /assets/themes.json), light/dark/system mode, density and the sidebar's state. */
export const theme = {
  prefs: { palette: "sidecar", mode: "system", density: "standard", sidebar: "expanded" },
  changes: 0, // counts saves, so a slow answer can't undo a newer choice
  listeners: new Set(),
  apply(p) {
    this.prefs = p;
    const root = document.documentElement;
    if (p.palette && p.palette !== "sidecar") root.dataset.palette = p.palette; else delete root.dataset.palette;
    if (p.mode === "light" || p.mode === "dark") root.dataset.theme = p.mode; else delete root.dataset.theme;
    if (p.density === "dense" || p.density === "comfy") root.dataset.density = p.density; else delete root.dataset.density;
    if (p.sidebar === "collapsed") root.dataset.sidebar = p.sidebar; else delete root.dataset.sidebar;
    try { localStorage.setItem("sidecar.theme", JSON.stringify(p)); } catch { /* ignore */ }
    for (const fn of this.listeners) fn();
  },
  async load() {
    const n = this.changes;
    const saved = await api("GET", "/api/prefs");
    if (n === this.changes) this.apply(saved);
  },
  async save(p) {
    const before = this.prefs;
    const n = ++this.changes;
    this.apply(p); // feel instant; roll back if the Sidecar refuses
    try {
      const saved = await api("PUT", "/api/prefs", p);
      if (n === this.changes) this.apply(saved);
    } catch (e) {
      if (n === this.changes) this.apply(before);
      throw e;
    }
  },
};
