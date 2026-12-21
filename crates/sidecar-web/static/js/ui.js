// Shared page building blocks and labels: status tiles, sections, sub-grids, folds.

import { $, h, icon } from "./core.js";

export const TS_STATE = {
  Running: ["Connected", "ok"], NeedsLogin: ["Needs sign-in", "warn"],
  NeedsMachineAuth: ["Waiting for approval", "warn"], Stopped: ["Stopped", "warn"],
  Starting: ["Starting", "warn"], NoState: ["Not set up", "bad"],
};
export const KIND = { wifi: "Wi-Fi", ethernet: "Ethernet", usb_host: "Computer (USB)", vpn: "VPN", other: "Other" };

export function statusTile(label, iconName) {
  const value = h("div", { class: "value muted" }, "…");
  return { el: h("div", { class: "status" }, h("div", { class: "label" }, icon(iconName), label), value), value };
}
export function setStatus(t, text, cls) { t.value.textContent = text; t.value.className = `value ${cls || ""}`; }

// Section pages: full-width sections, one per row (see .sections in app.css).
export function sections(...cards) { return h("div", { class: "sections" }, cards); }
// A section's own parts side by side; wraps to one column when narrow.
export function subgrid(...parts) { return h("div", { class: "subgrid" }, parts.map((p) => h("div", {}, p))); }
// A part of a section that opens to show more. Remembers being open across
// refreshes, which redraw the section.
const openFolds = new Set();
export function fold(key, title, ...content) {
  const d = h("details", { class: "fold", open: openFolds.has(key) }, h("summary", {}, icon("chevron-right"), title), content);
  d.addEventListener("toggle", () => { if (d.open) openFolds.add(key); else openFolds.delete(key); });
  return d;
}
