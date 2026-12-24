// Status bar along the bottom of the window.

import { $, api, h, icon } from "./core.js";
import { unlockButton, vault } from "./vault.js";
import { KIND, TS_STATE } from "./ui.js";
import { gone } from "./heartbeat.js";

/**
 * The strip along the bottom of the window: internet, live speed, Tailscale, VPN, vault and
 * whether the Sidecar itself is answering. Cheap on the Pi: byte counters every 2 s (a read
 * of /proc/net/dev), everything else every 15 s, nothing while the tab is hidden.
 */
export const statusBar = (() => {
  const bar = () => $("#statusbar");
  const item = (id, ic, title) => h("div", { class: "sb-item", id: `sb-${id}`, title },
    icon(ic), h("span", { class: "sb-dot", "aria-hidden": "true" }), h("span", { class: "sb-text" }, "…"));
  let last = null; // previous traffic sample
  let primary = null;
  let timers = [];

  function set(id, text, cls, title) {
    const el = $(`#sb-${id}`);
    if (!el) return;
    el.dataset.state = cls || "";
    el.querySelector(".sb-text").textContent = text;
    if (title) el.title = title;
  }

  function rate(bytesPerSec) {
    const units = ["B/s", "KB/s", "MB/s", "GB/s"];
    let v = Math.max(0, bytesPerSec), i = 0;
    while (v >= 1000 && i < units.length - 1) { v /= 1000; i += 1; }
    return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
  }

  async function network() {
    try {
      const n = await api("GET", "/api/network");
      primary = n.primary || null;
      const ks = n.kill_switch;
      if (ks && ks.blocking) set("net", "Blocked by kill switch", "bad");
      else if (!n.primary) set("net", "No internet", "bad");
      else {
        const i = n.interfaces.find((x) => x.name === n.primary);
        const via = i ? (i.connection || KIND[i.kind] || i.name) : n.primary;
        const extra = n.connectivity === "portal" ? " · sign-in page" : n.connectivity === "limited" ? " · limited" : "";
        set("net", `${via}${extra}`, n.connectivity === "full" ? "ok" : "warn",
          `Internet via ${i ? KIND[i.kind] || i.kind : n.primary} (${n.primary})${i && i.ipv4[0] ? ` · ${i.ipv4[0]}` : ""}`);
      }
      const vpn = Array.isArray(n.vpn) ? n.vpn.find((v) => v.active) : null;
      set("vpn", vpn ? (vpn.full_tunnel ? `${vpn.name} · all traffic` : vpn.name) : "Off", vpn ? "ok" : "");
    } catch { set("net", "Unknown", "warn"); }
  }

  async function tailscale() {
    try {
      const s = await api("GET", "/api/tailscale");
      const [label, cls] = TS_STATE[s.backend_state] || [s.backend_state || "Unknown", "warn"];
      const online = (s.peers || []).filter((p) => p.online).length;
      set("ts", s.backend_state === "Running" ? `${label} · ${online} online` : label, cls);
    } catch { set("ts", "Not running", "warn"); }
  }

  async function traffic() {
    try {
      const t = await api("GET", "/api/traffic");
      // The interface carrying internet traffic; all of them if it isn't in the counters.
      const pick = (s) => { const m = s.interfaces.filter((i) => i.name === primary); return m.length ? m : s.interfaces; };
      if (last && t.at_ms > last.at_ms) {
        const secs = (t.at_ms - last.at_ms) / 1000;
        let rx = 0, tx = 0;
        for (const i of pick(t)) {
          const p = last.interfaces.find((x) => x.name === i.name);
          if (p && i.rx_bytes >= p.rx_bytes && i.tx_bytes >= p.tx_bytes) { rx += i.rx_bytes - p.rx_bytes; tx += i.tx_bytes - p.tx_bytes; }
        }
        $("#sb-down .sb-text").textContent = rate(rx / secs);
        $("#sb-up .sb-text").textContent = rate(tx / secs);
      }
      last = t;
    } catch { /* keep the last reading */ }
  }

  function showVault(st) {
    set("vault", st === "unlocked" ? "Unlocked" : st === "locked" ? "Locked" : "Not set up",
      st === "unlocked" ? "ok" : "warn");
    vaultAction(unlockButton("sc-btn sc-btn--soft sc-btn--1"));
  }

  function vaultAction(button) {
    const el = $("#sb-vault");
    if (!el) return;
    const old = el.querySelector("button");
    if (old) old.remove();
    if (button) el.append(button);
  }

  function every(ms, fn) {
    fn();
    timers.push(setInterval(() => { if (!document.hidden && !gone) fn(); }, ms));
  }

  return {
    start() {
      const down = h("div", { class: "sb-item sb-speed", id: "sb-down", title: "Download speed" }, icon("arrow-down"), h("span", { class: "sb-text" }, "–"));
      const up = h("div", { class: "sb-item sb-speed", id: "sb-up", title: "Upload speed" }, icon("arrow-up"), h("span", { class: "sb-text" }, "–"));
      bar().replaceChildren(
        item("net", "globe", "Internet"), down, up,
        item("ts", "house", "Home network (Tailscale)"),
        item("vpn", "shield", "VPN"),
        item("vault", "lock", "Vault"),
        h("div", { class: "sb-spacer" }),
        item("link", "usb", "Connection to the Sidecar"));
      set("link", "Sidecar connected", "ok");
      vault.listeners.add(showVault);
      if (vault.state) showVault(vault.state);
      every(2000, traffic);
      every(15000, network);
      every(15000, tailscale);
      // It locks by itself when idle, and nothing else tells an open page.
      every(15000, () => { if (vault.state === "unlocked") vault.refresh().catch(() => {}); });
      document.addEventListener("visibilitychange", () => { if (!document.hidden && !gone) { network(); tailscale(); } });
    },
    refresh() { network(); tailscale(); },
    disconnected(label = "Sidecar not responding") {
      for (const t of timers) clearInterval(t);
      timers = [];
      for (const id of ["net", "ts", "vpn", "vault"]) set(id, "–", "");
      vaultAction(null);
      for (const id of ["down", "up"]) { const el = $(`#sb-${id} .sb-text`); if (el) el.textContent = "–"; }
      set("link", label, "bad");
    },
  };
})();
