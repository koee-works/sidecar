// Sleep, restart, shut down and wake.

import { $, api, errorBox, h, icon, relabel, skeleton, toast } from "./core.js";
import { vault } from "./vault.js";
import { fact } from "./ui.js";
import { leavePage } from "./router.js";

/**
 * Shut down, restart, sleep and wake. Each asks first, in place, naming what happens. The
 * vault locks before any of them except wake (the server does it too).
 */
const POWER = {
  sleep: {
    label: "Sleep", icon: "moon", busy: "Going to sleep…",
    ask: "Put the Sidecar to sleep?",
    detail: "Your vault locks, the processor slows down, and Wi-Fi turns off unless it's your internet connection. The USB link and Bluetooth stay on, so you can wake it here or from your phone.",
  },
  restart: {
    label: "Restart", icon: "rotate-ccw", busy: "Restarting…",
    ask: "Restart the Sidecar?",
    detail: "Your vault locks and the dashboard goes away for about a minute. This page comes back by itself.",
  },
  shutdown: {
    label: "Shut down", icon: "power", busy: "Shutting down…", danger: true,
    ask: "Shut down the Sidecar?",
    detail: "Your vault locks and the Sidecar switches off. To turn it back on, unplug it and plug it in again.",
  },
};

export const power = {
  sleeping: false,
  /** "shutdown", "restart" or "update" once one has been sent, so the disconnected screen says so. */
  expecting: null,
  listeners: new Set(),
  set(sleeping) {
    if (sleeping === this.sleeping) return;
    this.sleeping = sleeping;
    for (const fn of this.listeners) fn(sleeping);
  },
  async refresh() { this.set(!!(await api("GET", "/api/power")).sleeping); },
  async run(action) {
    if (action !== "wake") await leavePage();
    await api("POST", `/api/power/${action}`);
    if (action === "shutdown" || action === "restart") {
      this.expecting = action;
      vault.set("locked");
      showPoweringDown(action);
      return;
    }
    if (action === "sleep") vault.set("locked");
    this.set(action === "sleep");
    toast(action === "sleep" ? "The Sidecar is asleep." : "The Sidecar is awake.");
  },
};

/** A button that opens an inline "are you sure" panel naming the action. */
function powerControl(action, slot) {
  const p = POWER[action];
  return h("button", { type: "button", class: p.danger ? "danger" : "ghost", onclick: () => {
    const go = h("button", { type: "button", class: p.danger ? "danger" : "", onclick: async () => {
      go.disabled = true; cancel.disabled = true;
      go.setAttribute("aria-busy", "true");
      relabel(go, p.icon, p.busy);
      try { await power.run(action); slot.replaceChildren(); } catch (e) {
        slot.replaceChildren(errorBox(e));
      }
    } }, icon(p.icon), p.label);
    const cancel = h("button", { type: "button", class: "ghost", onclick: () => slot.replaceChildren() }, "Cancel");
    slot.replaceChildren(h("div", { class: "confirm", role: "group", "aria-label": p.ask },
      h("strong", {}, p.ask), h("p", { class: "muted" }, p.detail), h("div", { class: "row" }, go, cancel)));
    cancel.focus();
  } }, icon(p.icon), p.label);
}

function wakeButton() {
  return h("button", { type: "button", onclick: async (ev) => {
    const b = ev.currentTarget;
    b.disabled = true; b.setAttribute("aria-busy", "true");
    try { await power.run("wake"); } catch (e) { toast(e.message); b.disabled = false; b.removeAttribute("aria-busy"); }
  } }, icon("sun"), "Wake up");
}

export function powerCard() {
  const body = h("div", {}, skeleton(2));
  const draw = () => {
    const slot = h("div", {});
    body.replaceChildren(
      h("dl", { class: "facts" }, fact("activity", "State", power.sleeping ? "Asleep" : "Awake", power.sleeping ? "warn" : "ok")),
      h("div", { class: "row power-row" },
        power.sleeping ? wakeButton() : powerControl("sleep", slot),
        powerControl("restart", slot), powerControl("shutdown", slot)),
      slot);
  };
  power.refresh().then(draw).catch((e) => body.replaceChildren(errorBox(e)));
  power.listeners.add(draw);
  const card = h("section", { class: "card", "aria-labelledby": "p-title" },
    h("div", { class: "card-head" }, h("h2", { id: "p-title" }, icon("power"), "Power")), body);
  card.dispose = () => power.listeners.delete(draw);
  return card;
}

/** Shown on Home while asleep. */
export function sleepBanner() {
  const el = h("div", { class: "banner sleep-banner", role: "status", hidden: true });
  const draw = () => {
    el.hidden = !power.sleeping;
    el.replaceChildren(icon("moon"), h("strong", {}, "The Sidecar is asleep."),
      h("span", { class: "muted" }, " Wi-Fi may be off and the vault is locked."), h("div", { class: "row" }, wakeButton()));
  };
  power.refresh().then(draw).catch(() => {});
  power.listeners.add(draw);
  el.dispose = () => power.listeners.delete(draw);
  return el;
}

export function showPoweringDown(action) {
  const [title, text] = {
    restart: ["Restarting the Sidecar", "This page reconnects by itself once it's back, usually within a minute."],
    update: ["Updating the Sidecar", "It's restarting into the new version. This page reconnects by itself once it's back, usually within two minutes. Keep it plugged in until then."],
    shutdown: ["Shutting down the Sidecar", "Wait until the green light stops flashing, then it's safe to unplug. To turn it back on, plug it in again."],
  }[action];
  $("#main").replaceChildren(h("div", { class: "gate" }, h("div", { class: "card", role: "status" },
    h("h1", {}, title), h("p", { class: "muted" }, text))));
  $("#lock-btn").hidden = true;
}
