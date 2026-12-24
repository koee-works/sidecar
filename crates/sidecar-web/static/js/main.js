// Entry point: wires up the shell and starts the router.

import { $, api } from "./core.js";
import { lockVault, openVaultDialog, vault } from "./vault.js";
import { leavePage, markNav, navigate } from "./router.js";
import { addons, renderAddonLinks } from "./addons.js";
import { theme } from "./prefs.js";
import { startSidebar } from "./sidebar.js";
import { gone, startHeartbeat } from "./heartbeat.js";
import { statusBar } from "./statusbar.js";

document.addEventListener("DOMContentLoaded", () => {
  $("#lock-btn").addEventListener("click", async () => {
    if (vault.state !== "unlocked") { openVaultDialog(); return; }
    // Save any open note before the key goes away.
    await leavePage();
    await lockVault();
    navigate();
  });
  startSidebar();
  theme.load().catch(() => { /* keep the cached theme */ });
  api("GET", "/api/me").then((me) => { $("#who").textContent = me.name || me.user || ""; }).catch(() => {});
  vault.refresh().catch(() => {});
  addons.listeners.add(() => { renderAddonLinks(); markNav(); });
  addons.refresh();
  statusBar.start();
  window.addEventListener("hashchange", () => { if (!gone) navigate(); });
  startHeartbeat();
  navigate();
  // Lets the browser offer "Install app" (taskbar icon, own window). Needs a trusted HTTPS
  // certificate; with the prototype's local certificate the browser just skips it.
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
});
