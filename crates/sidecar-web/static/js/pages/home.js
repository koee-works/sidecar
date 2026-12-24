// Home page: status tiles, clock, calendar, usage and app tiles.

import { $, api, h, icon } from "../core.js";
import { unlockButton, vault } from "../vault.js";
import { KIND, pageHead, setStatus, statusTile, TS_STATE } from "../ui.js";
import { sleepBanner } from "../power.js";
import { updateNotice } from "../update.js";
import { addons, isInstalled } from "../addons.js";
import { gone } from "../heartbeat.js";
import { clockCard } from "../home/clock.js";
import { calendarCard } from "../home/calendar.js";
import { usageCard } from "../home/usage.js";

const USAGE_EVERY_MS = 3000;

export function renderHome(main) {
  const internet = statusTile("Internet", "globe");
  const tailscale = statusTile("Home network (Tailscale)", "house");
  const vaultTile = statusTile("Vault", "lock");
  const asleep = sleepBanner();
  const clock = clockCard();
  const calendar = calendarCard();
  const usage = usageCard();
  const tick = () => { const now = new Date(); clock.tick(now); calendar.tick(now); };
  const measure = () => { if (!document.hidden && !gone) usage.refresh(); };
  const tiles = h("div", { class: "tiles" });
  const tile = (href, ic, name, text) => h("a", { class: "tile", href }, icon(ic, "sc-icon--lg"), h("strong", {}, name), h("span", {}, text));
  const drawTiles = () => tiles.replaceChildren(
    tile("#/notes", "notebook-pen", "Notes", "Encrypted markdown notes"),
    tile("#/files", "folder", "Files", "Encrypted files, and this computer's"),
    ...addons.list.filter(isInstalled).map((a) => tile(`#/addon/${a.id}`, a.icon, a.name, a.summary)),
    tile("#/network", "network", "Network", "Wi-Fi, USB link and Tailscale"),
    tile("#/settings", "settings", "Settings", "Vault, account, updates and power"));
  drawTiles();
  addons.listeners.add(drawTiles);
  main.append(h("div", { class: "page" },
    pageHead("layout-dashboard", "Home", "Your Sidecar at a glance."),
    asleep,
    updateNotice(),
    h("div", { class: "status-strip" }, internet.el, tailscale.el, vaultTile.el),
    h("div", { class: "home-cards-room" }, h("div", { class: "home-cards" }, clock.el, calendar.el, usage.el)),
    h("h3", {}, icon("app-window"), "Apps"),
    tiles));

  tick();
  measure();
  // The processor's load is the difference between two readings, so take the second one soon.
  const timers = [setInterval(tick, 1000), setInterval(measure, USAGE_EVERY_MS), setTimeout(measure, 1000)];

  api("GET", "/api/network").then((n) => {
    if (!n.primary) return setStatus(internet, "Offline", "warn");
    const i = n.interfaces.find((x) => x.name === n.primary);
    const via = i ? (i.connection || KIND[i.kind] || i.name) : n.primary;
    const cls = n.connectivity === "full" ? "ok" : "warn";
    const extra = n.connectivity === "portal" ? " (sign-in page)" : n.connectivity === "limited" ? " (limited)" : "";
    setStatus(internet, `Via ${via}${extra}`, cls);
  }).catch(() => setStatus(internet, "Unknown", "warn"));

  api("GET", "/api/tailscale").then((s) => {
    const [label, cls] = TS_STATE[s.backend_state] || [s.backend_state || "Unknown", "warn"];
    setStatus(tailscale, label, cls);
  }).catch(() => setStatus(tailscale, "Not running", "warn"));

  const unlock = h("div", { class: "status-action" });
  vaultTile.el.append(unlock);
  const showVault = (st) => {
    setStatus(vaultTile,
      st === "unlocked" ? "Unlocked" : st === "locked" ? "Locked" : "Not set up",
      st === "unlocked" ? "ok" : "warn");
    unlock.replaceChildren(...[unlockButton("sc-btn")].filter(Boolean));
  };
  vault.refresh().then(() => showVault(vault.state)).catch(() => setStatus(vaultTile, "Unknown", "warn"));
  vault.listeners.add(showVault);
  return () => { timers.forEach(clearInterval); vault.listeners.delete(showVault); addons.listeners.delete(drawTiles); asleep.dispose(); };
}
