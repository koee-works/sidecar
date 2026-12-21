// Display preferences (palette, light/dark, density), saved on the Sidecar.

import { api } from "./core.js";

/** Display theme: palette (from /assets/themes.json), light/dark/system mode and density. */
export const theme = {
  prefs: { palette: "sidecar", mode: "system", density: "standard" },
  apply(p) {
    this.prefs = p;
    const root = document.documentElement;
    if (p.palette && p.palette !== "sidecar") root.dataset.palette = p.palette; else delete root.dataset.palette;
    if (p.mode === "light" || p.mode === "dark") root.dataset.theme = p.mode; else delete root.dataset.theme;
    if (p.density === "dense" || p.density === "comfy") root.dataset.density = p.density; else delete root.dataset.density;
    try { localStorage.setItem("sidecar.theme", JSON.stringify(p)); } catch { /* ignore */ }
  },
  async load() { this.apply(await api("GET", "/api/prefs")); },
  async save(p) {
    const before = this.prefs;
    this.apply(p); // feel instant; roll back if the Sidecar refuses
    try { this.apply(await api("PUT", "/api/prefs", p)); } catch (e) { this.apply(before); throw e; }
  },
};
