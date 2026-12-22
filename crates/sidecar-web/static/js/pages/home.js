// Home page: status tiles and app tiles.

import { $, api, h, icon } from "../core.js";
import { vault } from "../vault.js";
import { KIND, setStatus, statusTile, TS_STATE } from "../ui.js";
import { sleepBanner } from "../power.js";
import { updateNotice } from "../update.js";

export function renderHome(main) {
  const internet = statusTile("Internet", "globe");
  const tailscale = statusTile("Home network (Tailscale)", "house");
  const vaultTile = statusTile("Vault", "lock");
  const asleep = sleepBanner();
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Home"), h("p", { class: "muted" }, "Your Sidecar at a glance."))),
    asleep,
    updateNotice(),
    h("div", { class: "status-strip" }, internet.el, tailscale.el, vaultTile.el),
    h("h3", {}, "Apps"),
    h("div", { class: "tiles" },
      h("a", { class: "tile", href: "#/notes" }, icon("notebook-pen", "sc-icon--lg"), h("strong", {}, "Notes"), h("span", {}, "Encrypted markdown notes")),
      h("a", { class: "tile", href: "#/files" }, icon("folder", "sc-icon--lg"), h("strong", {}, "Files"), h("span", {}, "Encrypted files, and this computer's")),
      h("a", { class: "tile", href: "#/network" }, icon("network", "sc-icon--lg"), h("strong", {}, "Network"), h("span", {}, "Wi-Fi, USB link and Tailscale")),
      h("a", { class: "tile", href: "#/settings" }, icon("settings", "sc-icon--lg"), h("strong", {}, "Settings"), h("span", {}, "Vault, account, updates and power")))));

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

  const showVault = (st) => setStatus(vaultTile,
    st === "unlocked" ? "Unlocked" : st === "locked" ? "Locked" : "Not set up",
    st === "unlocked" ? "ok" : "warn");
  vault.refresh().then(() => showVault(vault.state)).catch(() => setStatus(vaultTile, "Unknown", "warn"));
  vault.listeners.add(showVault);
  return () => { vault.listeners.delete(showVault); asleep.dispose(); };
}
