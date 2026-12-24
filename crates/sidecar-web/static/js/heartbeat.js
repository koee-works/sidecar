// Hides the page when the Sidecar stops answering.

import { $, h, icon } from "./core.js";
import { dropVaultDialog, vault } from "./vault.js";
import { dropPage } from "./router.js";
import { dropFrames } from "./addons.js";
import { power, showPoweringDown } from "./power.js";
import { statusBar } from "./statusbar.js";

// When the Sidecar stops answering for 5 s (unplugged, or out of range), hide everything on
// the page: on a borrowed computer the tab may stay open after the owner walks away. When it
// answers again, reload, which lands on sign-in if the session ended meanwhile.
const GONE_AFTER_MS = 5000;
let lastAlive = Date.now();
export let gone = false;

function hideEverything() {
  gone = true;
  dropPage();
  dropFrames(true);
  vault.listeners.clear();
  dropVaultDialog();
  for (const el of document.querySelectorAll("textarea, input")) el.value = "";
  if (power.expecting) {
    showPoweringDown(power.expecting);
    $("#who").textContent = "";
    statusBar.disconnected(power.expecting === "shutdown" ? "Sidecar off" : "Sidecar restarting");
    return;
  }
  $("#main").replaceChildren(h("div", { class: "gate" }, h("div", { class: "card", role: "alert" },
    h("h1", {}, icon("unplug", "sc-icon--md"), "Sidecar disconnected"),
    h("p", { class: "muted" }, "Your notes and files are hidden because the Sidecar stopped answering. Plug it back in and this page signs you in again."))));
  $("#lock-btn").hidden = true;
  $("#who").textContent = "";
  statusBar.disconnected();
  document.title = "Sidecar (disconnected)";
}

async function heartbeat() {
  try {
    const res = await fetch("/api/alive", { credentials: "same-origin", cache: "no-store" });
    if (res.status === 401 || (gone && res.ok)) { location.reload(); return; }
    lastAlive = Date.now();
  } catch {
    if (!gone && Date.now() - lastAlive >= GONE_AFTER_MS) hideEverything();
  }
}

export function startHeartbeat() {
  setInterval(heartbeat, 1500);
  // Background tabs get slow timers; check as soon as the tab is shown again.
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) heartbeat();
  });
}
