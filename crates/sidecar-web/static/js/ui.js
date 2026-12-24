// Shared page building blocks and labels: status tiles, sections, sub-grids, folds.

import { $, h, icon } from "./core.js";

export const TS_STATE = {
  Running: ["Connected", "ok"], NeedsLogin: ["Needs sign-in", "warn"],
  NeedsMachineAuth: ["Waiting for approval", "warn"], Stopped: ["Stopped", "warn"],
  Starting: ["Starting", "warn"], NoState: ["Not set up", "bad"],
};
export const KIND = { wifi: "Wi-Fi", ethernet: "Ethernet", usb_host: "Computer (USB)", vpn: "VPN", other: "Other" };
export const KIND_ICON = { wifi: "wifi", ethernet: "cable", usb_host: "usb", vpn: "shield", other: "network" };
const STATE_ICON = { ok: "circle-check", warn: "triangle-alert", bad: "circle-x" };

/** One line of a dl.facts: icon, label, value. `state` is a class for the value; ok, warn and bad also give it an icon. */
export function fact(iconName, label, value, state = "") {
  return [h("dt", {}, icon(iconName), label), h("dd", { class: state }, STATE_ICON[state] ? icon(STATE_ICON[state]) : null, value)];
}

export function statusTile(label, iconName) {
  const value = h("div", { class: "value muted" }, "…");
  return { el: h("div", { class: "status" }, h("div", { class: "label" }, icon(iconName), label), value), value };
}
export function setStatus(t, text, cls) { t.value.textContent = text; t.value.className = `value ${cls || ""}`; }

/**
 * The top of every page: its H1 (icon and name) and a line on what it is for. `actions` sit
 * at the right. It stays in place while the page loads or the vault is locked.
 */
export function pageHead(iconName, title, about, ...actions) {
  return h("div", { class: "page-head" },
    h("div", {}, h("h1", {}, icon(iconName, "sc-icon--md"), title), about ? h("p", { class: "muted" }, about) : null), actions);
}

// Section pages: full-width sections, one per row (see .sections in app.css).
export function sections(...cards) { return h("div", { class: "sections" }, cards); }
// A section's own parts side by side; wraps to one column when narrow.
export function subgrid(...parts) { return h("div", { class: "subgrid" }, parts.map((p) => h("div", {}, p))); }
/**
 * Country list for the Wi-Fi radio, named in the browser's language. Starts on `current`, or
 * on the browser's own region as a guess the owner can see and change.
 */
export function countrySelect(id, codes, current) {
  const names = new Intl.DisplayNames(undefined, { type: "region" });
  const guess = current || (/-([A-Z]{2})\b/.exec(navigator.language) || [])[1];
  const start = codes.includes(guess) ? guess : "";
  const list = codes.map((c) => [c, names.of(c)]).sort((a, b) => a[1].localeCompare(b[1]));
  return h("select", { id },
    h("option", { value: "", selected: start === "" }, "Choose a country"),
    list.map(([c, name]) => h("option", { value: c, selected: c === start }, name)));
}
// A part of a section that opens to show more. Remembers being open across
// refreshes, which redraw the section.
const openFolds = new Set();
export function fold(key, iconName, title, ...content) {
  const d = h("details", { class: "fold", open: openFolds.has(key) }, h("summary", {}, icon("chevron-right"), icon(iconName), title), content);
  d.addEventListener("toggle", () => { if (d.open) openFolds.add(key); else openFolds.delete(key); });
  return d;
}
