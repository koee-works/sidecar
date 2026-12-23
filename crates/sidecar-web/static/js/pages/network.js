// Network page: uplinks, Wi-Fi, VPN, kill switch and confirm-or-roll-back changes.

import { $, api, ApiError, errorBox, h, icon, relabel, skeleton, toast } from "../core.js";
import { countrySelect, fact, fold, KIND, KIND_ICON, sections, subgrid, TS_STATE } from "../ui.js";

const SECURITY = { open: "Open", owe: "Enhanced open", wep: "WEP", wpa: "WPA", wpa2: "WPA2", wpa3: "WPA3", enterprise: "Enterprise" };
const UPLINK = { ethernet: "Ethernet", known_wifi: "Wi-Fi", host_shared: "Shared by this computer", phone_hotspot: "Phone hotspot" };
const UPLINK_ICON = { ethernet: "cable", known_wifi: "wifi", host_shared: "laptop", phone_hotspot: "smartphone" };
const OS_ICON = { linux: "server", windows: "monitor", macos: "laptop", ios: "smartphone", android: "smartphone" };
const strengthIcon = (percent) => (percent >= 70 ? "wifi" : percent >= 45 ? "wifi-high" : percent >= 20 ? "wifi-low" : "wifi-zero");
const HOST = { windows_ics: "Windows", mac_internet_sharing: "Mac", linux_shared: "Linux", unknown: "this computer" };
function band(mhz) { return mhz >= 5925 ? "6 GHz" : mhz >= 4900 ? "5 GHz" : mhz ? "2.4 GHz" : ""; }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/**
 * Runs a network change that the Pi may roll back. Changes like joining Wi-Fi can cut the
 * browser off, so the Pi applies them, waits for this page to confirm it can still reach
 * the dashboard, and undoes them by itself if no confirmation arrives in time.
 *
 * `start` is a function returning the API answer. An answer with {id, token} is a pending
 * change and goes through confirmation; any other answer is returned as is (older helpers
 * apply changes directly).
 */
async function runChange(start, { onStatus } = {}) {
  const p = await start();
  if (!p || !p.id || !p.token) return p;

  const panel = changePanel(p);
  const deadline = Date.now() + p.rollback_in_secs * 1000;
  let undone = false;
  panel.undo.addEventListener("click", async () => {
    undone = true;
    panel.undo.disabled = true;
    try { await api("POST", "/api/net/rollback", { id: p.id }); panel.set("Undone. The previous settings are back.", "muted"); }
    catch (e) { panel.set(e.message, "error"); }
    panel.close(4000);
  });
  const tick = setInterval(() => {
    const left = Math.max(0, Math.ceil((deadline - Date.now()) / 1000));
    panel.count.textContent = left ? `Undoes itself in ${left} s unless the Sidecar stays reachable.` : "";
  }, 250);

  try {
    while (!undone && Date.now() < deadline) {
      try {
        await api("POST", "/api/net/confirm", { id: p.id, token: p.token });
        panel.set(`${p.description}: done.`, "ok");
        panel.close(3000);
        return { confirmed: p.id };
      } catch (e) {
        if (e.status === 502 || e.status === 400 || e.status === 404) {
          panel.set(`${p.description}: didn't work, so the Pi put the old settings back. ${e.message}`, "error");
          panel.close(8000);
          throw e;
        }
        if (onStatus) onStatus(e.status === 0 ? "Waiting for the Sidecar to come back…" : "Checking…");
        await sleep(2000);
      }
    }
    if (undone) throw new ApiError("Undone.", 0);
    panel.set("No confirmation in time, so the Pi put the old settings back.", "error");
    panel.close(8000);
    throw new ApiError("Rolled back.", 0);
  } finally {
    clearInterval(tick);
    panel.undo.disabled = true;
  }
}

function changePanel(p) {
  const msg = h("div", { class: "change-msg" }, `${p.description}…`);
  const count = h("div", { class: "change-count muted" });
  const undo = h("button", { type: "button", class: "ghost small" }, icon("undo-2"), "Undo");
  const el = h("div", { class: "change-panel", role: "status", "aria-live": "polite" },
    h("div", {}, msg, count), undo);
  document.body.append(el);
  return {
    count, undo,
    set(text, cls) { msg.textContent = text; msg.className = `change-msg ${cls || ""}`; count.textContent = ""; },
    close(ms) { setTimeout(() => el.remove(), ms); },
  };
}

export function renderNetwork(main) {
  const conns = h("div", {}, skeleton(3));
  const wifi = h("div", { "aria-live": "polite" }, skeleton(4));
  const ts = h("div", { "aria-live": "polite" }, skeleton(3));
  const vpnBox = h("div", {}, skeleton(2));
  const scanBtn = h("button", { type: "button", class: "ghost small" }, icon("refresh-cw"), "Scan again");
  const tsBtn = h("button", { type: "button", class: "ghost small" }, icon("refresh-cw"), "Refresh");
  // Rescan Wi-Fi and reconnect saved networks that are down or have no internet.
  const reconnectBtn = h("button", { type: "button", class: "ghost small", title: "Reconnect saved networks that are down or have no internet", onclick: async () => {
    reconnectBtn.disabled = true; reconnectBtn.setAttribute("aria-busy", "true");
    try { const r = await api("POST", "/api/rescue/command", { cmd: "refresh" }); toast(r.message); }
    catch (e) { toast(e.message); }
    reconnectBtn.disabled = false; reconnectBtn.removeAttribute("aria-busy");
    setTimeout(refreshAll, 3000);
  } }, icon("rotate-ccw"), "Reconnect");
  const vpnCard = h("section", { class: "card", "aria-labelledby": "v-title", hidden: true },
    h("div", { class: "card-head" }, h("h2", { id: "v-title" }, icon("shield-check"), "VPN profiles")), vpnBox);

  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, icon("network", "sc-icon--md"), "Network"),
      h("p", { class: "muted" }, "How the Sidecar reaches the internet and your home network."))),
    sections(
      h("section", { class: "card", "aria-labelledby": "c-title" },
        h("div", { class: "card-head" }, h("h2", { id: "c-title" }, icon("arrow-right-left"), "Connections"), reconnectBtn), conns),
      h("section", { class: "card", "aria-labelledby": "t-title" },
        h("div", { class: "card-head" }, h("h2", { id: "t-title" }, icon("house"), "Tailscale"), tsBtn), ts),
      h("section", { class: "card", "aria-labelledby": "w-title" },
        h("div", { class: "card-head" }, h("h2", { id: "w-title" }, icon("wifi"), "Wi-Fi networks"), scanBtn), wifi),
      vpnCard)));

  function refreshAll() { loadConns(); loadWifi(false); loadTs(); }

  // ---- captive portals (hotel and cafe sign-in pages)
  let signingIn = null;
  let portalTimer = null;
  function portalBanner(p, ks) {
    const name = p.network ? `"${p.network}"` : "This network";
    const open = async (ev) => {
      // Open the tab while the click still counts (pop-up blockers), then point it at the
      // sign-in page once the Sidecar has it ready.
      const w = window.open("about:blank", "_blank");
      ev.target.disabled = true;
      try {
        const r = await api("POST", "/api/net/portal", { open: true });
        if (w) { w.opener = null; w.location.href = r.url; }
        else toast(`Your browser blocked the new tab. Open ${r.url} yourself.`);
        signingIn = p.network || "the network";
      } catch (e) { if (w) w.close(); toast(e.message); }
      ev.target.disabled = false;
      loadConns();
    };
    const stop = async (ev) => {
      ev.target.disabled = true;
      try { await api("POST", "/api/net/portal", { open: false }); signingIn = null; } catch (e) { toast(e.message); }
      loadConns();
    };
    const armed = ks && Array.isArray(ks.armed_for) && ks.armed_for.length;
    const vpnNote = armed ? h("p", { class: "hint" }, "Your VPN stays on. Only the sign-in page goes around it, and the VPN reconnects once you're signed in.") : null;
    const fallback = h("p", { class: "hint" }, "Page doesn't load? Turn on internet sharing on this computer, or join another network below.");
    if (p.sign_in) {
      const mins = Math.max(1, Math.ceil(p.sign_in.expires_in_secs / 60));
      return h("div", { class: "banner portal-banner", role: "status" },
        h("p", {}, icon("log-in"), h("strong", {}, "Sign-in page open. "),
          `Finish signing in to ${p.network || "the network"} in the other tab. The Sidecar notices within a few seconds. The page closes in ${mins} min.`),
        vpnNote, fallback,
        h("span", { class: "row" },
          h("button", { type: "button", class: "small", onclick: open }, icon("external-link"), "Open sign-in page again"),
          h("button", { type: "button", class: "ghost small", onclick: stop }, icon("x"), "Stop")));
    }
    return h("div", { class: "banner portal-banner", role: "status" },
      h("p", {}, icon("log-in"), h("strong", {}, `${name} wants you to sign in. `),
        "Hotels and cafes often ask you to accept terms or enter a room number first. The Sidecar won't use this network until then."),
      h("p", { class: "hint" }, "Opens the network's page in a new tab, loaded by the Sidecar over its own connection. This computer's connection isn't used."),
      vpnNote,
      h("span", { class: "row" },
        h("button", { type: "button", class: "small", onclick: open }, icon("external-link"), "Open sign-in page")));
  }

  async function loadConns() {
    try {
      const n = await api("GET", "/api/network");
      const parts = [];
      if (n.pending_change) {
        parts.push(h("p", { class: "banner" }, icon("timer"),
          `${n.pending_change.description} is waiting for confirmation. It undoes itself in ${n.pending_change.rollback_in_secs} s.`,
          h("span", { class: "row" }, h("button", { type: "button", class: "ghost small", onclick: async () => {
            try { await api("POST", "/api/net/rollback", { id: n.pending_change.id }); toast("Undone."); } catch (e) { toast(e.message); }
            refreshAll();
          } }, icon("undo-2"), "Undo now"))));
      }
      const ks = n.kill_switch;
      if (ks && ks.blocking) {
        parts.push(h("div", { class: "banner bad-banner", role: "alert" },
          icon("shield-off"), h("strong", {}, "No internet: the kill switch is on."),
          ` ${(ks.armed_for || []).join(", ") || "A full-tunnel VPN"} dropped, so the Sidecar blocks all internet traffic instead of sending it unprotected. It comes back when the VPN reconnects. This computer's own internet isn't affected.`,
          h("span", { class: "row" }, (ks.armed_for || []).map((name) =>
            h("button", { type: "button", class: "ghost small", onclick: async (ev) => {
              ev.target.disabled = true;
              try { await runChange(() => api("POST", `/api/net/vpn/${encodeURIComponent(name)}/down`)); }
              catch (e) { if (e.message !== "Undone.") toast(e.message); }
              refreshAll();
            } }, `Turn off ${name}`)))));
      }
      if (n.setup_needed) {
        parts.push(h("p", { class: "warn" }, icon("wifi-off"), " No internet yet. Join a Wi-Fi network below, plug in Ethernet, or turn on internet sharing on this computer."));
      }
      if (n.portal) {
        parts.push(portalBanner(n.portal, ks));
        // Watch closely while a sign-in is open, so success shows within seconds.
        if (n.portal.sign_in) {
          signingIn = n.portal.network || "the network";
          clearTimeout(portalTimer);
          portalTimer = setTimeout(() => { if (main.isConnected && !document.hidden) loadConns(); }, 4000);
        }
      } else if (signingIn) {
        toast(`Signed in to ${signingIn}. The Sidecar can use it now.`);
        signingIn = null;
      }

      if (n.usb) parts.push(usbLine(n.usb));

      const ways = Array.isArray(n.uplinks) && n.uplinks.length ? [h("h3", {}, icon("route"), "Ways to the internet"),
        h("ul", { class: "list" }, n.uplinks.map((u) => {
          const name = h("span", { class: "name" }, icon(UPLINK_ICON[u.kind] || "globe"), UPLINK[u.kind] || u.kind, u.name ? h("span", { class: "meta" }, `  ${u.name}`) : null);
          if (u.active) name.append(h("span", { class: "tag ok" }, "In use"));
          const state = !u.healthy ? ["No internet", "warn"] : u.connectivity === "portal" ? ["Sign-in page", "warn"] : ["Working", "ok"];
          return h("li", {}, name, h("span", { class: `meta ${state[1]}` }, state[0]));
        }))] : null;
      const safety = n.settings ? settingsToggles(n.settings, ks) : null;
      if (ways || safety) parts.push(subgrid(ways, safety));

      parts.push(fold("net-interfaces", "network", `Interfaces · ${n.interfaces.length}`,
        n.interfaces.length ? h("ul", { class: "list" }, n.interfaces.map((i) => {
          const up = i.state === "connected";
          const name = h("span", { class: "name" }, icon(KIND_ICON[i.kind] || "network"), KIND[i.kind] || i.kind, h("span", { class: "meta" }, `  ${i.name}`));
          if (i.name === n.primary) name.append(h("span", { class: "tag ok" }, "Internet"));
          const detail = up ? [i.connection, i.ipv4[0]].filter(Boolean).join(" · ") : i.state;
          return h("li", {}, name, h("span", { class: `meta ${up ? "" : "muted"}` }, detail));
        })) : h("p", { class: "empty" }, "No network interfaces found.")));
      conns.replaceChildren(...parts);

      if (Array.isArray(n.vpn)) renderVpn(n.vpn);
    } catch (e) { conns.replaceChildren(errorBox(e)); }
  }

  // ---- access and safety settings (each change is confirmed or rolled back)
  function settingsToggles(st, ks) {
    const toggle = (key, id, ic, label, hint, checked) => {
      const box = h("input", { type: "checkbox", role: "switch", class: "sc-switch", id, checked: checked ? true : null });
      box.addEventListener("change", async () => {
        const want = box.checked;
        box.disabled = true;
        try { await runChange(() => api("POST", "/api/net/settings", { [key]: want })); }
        catch (e) { box.checked = !want; if (e.message !== "Undone.") toast(e.message); }
        box.disabled = false;
        refreshAll();
      });
      return h("div", { class: "toggle" },
        h("label", { class: "inline", for: id }, box, h("span", {}, icon(ic), label, h("span", { class: "hint" }, hint))));
    };
    const armed = ks && Array.isArray(ks.armed_for) && ks.armed_for.length && !ks.blocking
      ? ` Watching ${ks.armed_for.join(", ")} now.` : "";
    return [
      h("h3", {}, icon("shield-check"), "Access and safety"),
      toggle("dashboard_on_networks", "set-dash", "layout-dashboard", "Also open the dashboard on Wi-Fi and other networks",
        st.dashboard_on_networks
          ? "On: anyone on the same network can reach your sign-in page. Turn off on public Wi-Fi."
          : "Off: only this computer (over USB) and your Tailscale devices can reach it.",
        st.dashboard_on_networks),
      toggle("kill_switch", "set-ks", "shield-alert", "Block internet if a full-tunnel VPN drops",
        "The Sidecar goes offline rather than send traffic outside the VPN. This computer isn't affected." + armed,
        st.kill_switch),
    ];
  }

  function usbLine(usb) {
    const m = usb.mode || {};
    let text, cls = "";
    if (m.mode === "shared") text = `Sharing the Sidecar's internet with this computer (${m.address})`;
    else if (m.mode === "client") text = `Using internet shared by ${HOST[m.host] || "this computer"} (${m.lease})`;
    else { text = "USB link is down"; cls = "warn"; }
    return h("dl", { class: "facts" },
      fact("usb", "USB link", text, cls),
      usb.dashboard_address ? fact("layout-dashboard", "Dashboard", usb.dashboard_address) : null);
  }

  // ---- VPN profiles (only shown when the helper reports them)
  function renderVpn(list) {
    vpnCard.hidden = false;
    const rows = list.map((v) => {
      const kindLabel = { wireguard: "WireGuard", openvpn: "OpenVPN", netbird: "NetBird", tailscale: "Tailscale", zerotier: "ZeroTier" }[v.kind] || v.kind;
      const name = h("span", { class: "name" }, icon(v.active ? "shield-check" : "shield"), v.name, h("span", { class: "meta" }, `  ${kindLabel}`));
      if (v.detail) name.append(h("div", { class: "meta detail" }, v.detail));
      if (v.active) name.append(h("span", { class: "tag ok" }, v.full_tunnel ? "On · all traffic" : "On"));
      const toggle = h("button", { type: "button", class: "ghost small" },
        icon(v.kind === "zerotier" ? "log-out" : "power"), v.kind === "zerotier" ? "Leave" : v.active ? "Turn off" : "Turn on");
      toggle.addEventListener("click", async () => {
        toggle.disabled = true;
        try {
          const dir = v.kind === "zerotier" || v.active ? "down" : "up";
          await runChange(() => api("POST", `/api/net/vpn/${encodeURIComponent(v.name)}/${dir}`));
        } catch (e) { if (e.message !== "Undone.") toast(e.message); }
        refreshAll();
      });
      const actions = h("span", { class: "row" }, toggle);
      if (v.kind === "netbird" && !v.active) {
        const setup = h("button", { type: "button", class: "ghost small" }, icon("log-in"), "Sign in");
        setup.addEventListener("click", () => netbirdSignIn(setup));
        actions.prepend(setup);
      }
      if (v.kind === "wireguard" || v.kind === "openvpn") {
        const del = h("button", { type: "button", class: "danger small" }, icon("trash-2"), "Remove");
        del.addEventListener("click", async () => {
          if (del.dataset.armed !== "1") {
            del.dataset.armed = "1"; relabel(del, "trash-2", `Remove “${v.name}”?`);
            setTimeout(() => { del.dataset.armed = ""; relabel(del, "trash-2", "Remove"); }, 4000);
            return;
          }
          try { await api("DELETE", `/api/net/vpn/${encodeURIComponent(v.name)}`); toast(`Removed ${v.name}.`); }
          catch (e) { toast(e.message); }
          loadConns();
        });
        actions.append(del);
      }
      return h("li", {}, name, actions);
    });
    vpnBox.replaceChildren(
      rows.length ? h("ul", { class: "list" }, rows) : h("p", { class: "empty" }, "No VPN profiles yet."),
      importForm(), zerotierForm());
  }

  function zerotierForm() {
    const details = fold("zerotier-join", "waypoints", "Join a ZeroTier network");
    const id = h("input", { type: "text", id: "zt-id", maxlength: "16", autocomplete: "off", spellcheck: "false", class: "mono" });
    const allowDefault = h("input", { type: "checkbox", id: "zt-default" });
    const err = h("div", { class: "error-text", role: "alert" });
    const go = h("button", { type: "submit", class: "small" }, icon("plug"), "Join");
    details.append(h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      const nid = id.value.trim().toLowerCase();
      if (!/^[0-9a-f]{16}$/.test(nid)) { err.textContent = "A ZeroTier network ID is 16 characters, 0-9 and a-f."; id.focus(); return; }
      go.disabled = true;
      try {
        await runChange(() => api("POST", "/api/net/zerotier/join", { network_id: nid, allow_default: allowDefault.checked }));
        toast("Joined. If the network needs approval, authorize this device in ZeroTier Central.");
        loadConns();
      } catch (e) { if (e.message !== "Undone.") err.textContent = e.message; go.disabled = false; }
    } },
      h("div", { class: "field" }, h("label", { for: "zt-id" }, "Network ID"), id,
        h("div", { class: "hint" }, "From ZeroTier Central or your network's admin.")),
      h("div", { class: "field row" }, allowDefault,
        h("label", { for: "zt-default", class: "inline" }, "Send all internet traffic through this network")),
      err, h("div", { class: "row" }, go)));
    return details;
  }

  // NetBird: sign in with a browser link and code, or a setup key from the NetBird admin.
  function netbirdSignIn(btn) {
    const box = h("div", { class: "join" });
    const key = h("input", { type: "password", id: "nb-key", autocomplete: "off" });
    const err = h("div", { class: "error-text", role: "alert" });
    const go = h("button", { type: "submit", class: "small" }, icon("plug"), "Connect NetBird");
    box.append(h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = ""; go.disabled = true;
      try {
        const r = await api("POST", "/api/net/netbird/up", key.value ? { setup_key: key.value } : {});
        if (r.auth_url && /^https:\/\//.test(r.auth_url)) {
          box.replaceChildren(
            h("p", {}, "Open this link, sign in, and enter the code if asked. The Sidecar finishes by itself."),
            h("p", {}, h("a", { href: r.auth_url, target: "_blank", rel: "noopener noreferrer" }, "Sign in to NetBird")),
            r.user_code ? h("p", {}, "Code: ", h("strong", {}, r.user_code)) : null);
        } else {
          toast(`NetBird: ${r.status || "connected"}`);
          loadConns();
        }
      } catch (e) { err.textContent = e.message; go.disabled = false; }
    } },
      h("div", { class: "field" }, h("label", { for: "nb-key" }, "Setup key (optional)"), key,
        h("div", { class: "hint" }, "Leave empty to sign in with your NetBird account in the browser.")),
      err, h("div", { class: "row" }, go)));
    btn.closest("li").after(h("li", { class: "has-join" }, box));
    btn.disabled = true;
    key.focus();
  }

  function importForm() {
    const details = fold("vpn-add", "plus", "Add a VPN profile");
    const kind = h("select", { id: "vpn-kind" },
      h("option", { value: "wireguard" }, "WireGuard (.conf)"),
      h("option", { value: "openvpn" }, "OpenVPN (.ovpn)"));
    const nameIn = h("input", { type: "text", id: "vpn-name", maxlength: "15", autocomplete: "off", spellcheck: "false" });
    const conf = h("textarea", { id: "vpn-conf", rows: "8", spellcheck: "false", class: "mono" });
    const user = h("input", { type: "text", id: "vpn-user", autocomplete: "off", spellcheck: "false" });
    const pass = h("input", { type: "password", id: "vpn-pass", autocomplete: "off" });
    const creds = h("div", { hidden: true },
      h("div", { class: "field" }, h("label", { for: "vpn-user" }, "VPN user name"), user),
      h("div", { class: "field" }, h("label", { for: "vpn-pass" }, "VPN password"), pass,
        h("div", { class: "hint" }, "From your VPN provider, often different from your account password.")));
    kind.addEventListener("change", () => { creds.hidden = kind.value !== "openvpn"; });
    const err = h("div", { class: "error-text", role: "alert" });
    const save = h("button", { type: "submit", class: "small" }, icon("plus"), "Add profile");
    details.append(h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      const name = nameIn.value.trim();
      if (!/^[a-z0-9_-]{1,15}$/.test(name)) { err.textContent = "Use 1 to 15 lowercase letters, digits, - or _."; nameIn.focus(); return; }
      if (name === "tailscale" || name === "netbird") { err.textContent = "That name is taken by a built-in VPN."; nameIn.focus(); return; }
      if (kind.value === "wireguard" && !conf.value.includes("[Interface]")) { err.textContent = "Paste the whole .conf file, starting with [Interface]."; conf.focus(); return; }
      if (kind.value === "openvpn" && !/^\s*remote\s/m.test(conf.value)) { err.textContent = "Paste the whole .ovpn file. It should have a \"remote\" line."; conf.focus(); return; }
      save.disabled = true;
      try {
        if (kind.value === "wireguard") {
          await api("POST", "/api/net/wireguard", { name, config: conf.value });
        } else {
          await api("POST", "/api/net/openvpn", { name, config: conf.value, username: user.value || null, password: pass.value || null });
        }
        conf.value = ""; pass.value = "";
        toast(`Added ${name}. Turn it on when you need it.`);
        loadConns();
      } catch (e) { err.textContent = e.message; save.disabled = false; }
    } },
      h("div", { class: "field" }, h("label", { for: "vpn-kind" }, "Type"), kind),
      h("div", { class: "field" }, h("label", { for: "vpn-name" }, "Name"), nameIn,
        h("div", { class: "hint" }, "Short, like home or office.")),
      h("div", { class: "field" }, h("label", { for: "vpn-conf" }, "Configuration file"), conf,
        h("div", { class: "hint" }, "From your VPN server or provider. It's stored on the Sidecar only.")),
      creds,
      err, h("div", { class: "row" }, save)));
    return details;
  }

  // ---- Wi-Fi
  let openJoin = null;
  async function loadWifi(rescan) {
    scanBtn.disabled = true;
    if (rescan) { scanBtn.replaceChildren(icon("refresh-cw"), "Scanning…"); scanBtn.setAttribute("aria-busy", "true"); }
    try {
      const radio = await api("GET", "/api/wifi/country");
      scanBtn.hidden = radio.needs_country;
      if (radio.needs_country) {
        wifi.replaceChildren(h("p", {}, "Wi-Fi is off. Each country has its own rules for Wi-Fi, so pick the one you're in to turn it on."),
          countryForm(radio, "Turn on Wi-Fi"));
        return;
      }
      const { networks } = await api("GET", `/api/wifi${rescan ? "?rescan=true" : ""}`);
      openJoin = null;
      const country = fold("wifi-country", "map-pin", "Wi-Fi country", countryForm(radio, "Save country"));
      if (!networks.length) { wifi.replaceChildren(h("p", { class: "empty" }, "No networks in range. Try scanning again."), country); return; }
      wifi.replaceChildren(h("ul", { class: "list" }, networks.map((n) => wifiRow(n))), country);
    } catch (e) {
      wifi.replaceChildren(errorBox(e));
    } finally {
      scanBtn.disabled = false;
      scanBtn.replaceChildren(icon("refresh-cw"), "Scan again");
      scanBtn.removeAttribute("aria-busy");
    }
  }

  function countryForm(radio, label) {
    const select = countrySelect("wifi-country", radio.countries, radio.country);
    const err = h("div", { class: "error-text", role: "alert" });
    const save = h("button", { type: "submit", class: "small" }, icon("check"), label);
    return h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (!select.value) { err.textContent = "Choose the country you're in."; select.focus(); return; }
      save.disabled = true; save.setAttribute("aria-busy", "true");
      try {
        await api("PUT", "/api/wifi/country", { country: select.value });
        toast(`Wi-Fi is on, set to ${select.selectedOptions[0].textContent}.`);
        await loadWifi(true);
      } catch (e) { err.textContent = e.message; save.disabled = false; save.removeAttribute("aria-busy"); }
    } },
      h("div", { class: "field" }, h("label", { for: "wifi-country" }, "Country you're in"), select,
        h("div", { class: "hint" }, "Change it here when you travel."), err),
      h("div", { class: "row" }, save));
  }

  function wifiRow(n) {
    const name = h("span", { class: "name" }, icon(strengthIcon(n.strength)), n.ssid);
    if (n.in_use) name.append(h("span", { class: "tag ok" }, "Connected"));
    const meta = h("span", { class: "meta" }, icon(n.security === "open" || n.security === "owe" ? "lock-open" : "lock"), `${SECURITY[n.security] || n.security} · ${band(n.frequency_mhz)} · ${n.strength}%`);
    const li = h("li", { class: "has-join" }, name, h("span", { class: "row" }, meta));
    if (!n.in_use && n.security !== "enterprise") {
      const joinBtn = h("button", { type: "button", class: "ghost small", "aria-expanded": "false" }, icon("plug"), "Join");
      joinBtn.addEventListener("click", () => toggleJoin(li, n, joinBtn));
      li.lastChild.append(joinBtn);
    }
    return li;
  }

  function toggleJoin(li, n, btn) {
    if (openJoin) { openJoin.form.remove(); openJoin.btn.setAttribute("aria-expanded", "false"); }
    if (openJoin && openJoin.btn === btn) { openJoin = null; return; }
    const needsPass = n.security !== "open" && n.security !== "owe";
    const id = "join-pass";
    const pass = needsPass ? h("input", { type: "password", id, autocomplete: "off", minlength: "8", maxlength: "64" }) : null;
    const err = h("div", { class: "error-text", role: "alert" });
    const submit = h("button", { type: "submit", class: "small" }, `Join ${n.ssid.length > 20 ? "network" : n.ssid}`);
    const form = h("form", { class: "join", onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (pass && (pass.value.length < 8 || pass.value.length > 64)) { err.textContent = "Wi-Fi passwords are 8 to 63 characters."; pass.focus(); return; }
      submit.disabled = true; submit.textContent = "Joining…";
      try {
        await runChange(
          () => api("POST", "/api/wifi/connect", { ssid: n.ssid, passphrase: pass ? pass.value : null }),
          { onStatus: (s) => { submit.textContent = s; } });
        toast(`Joined ${n.ssid}.`);
        openJoin = null;
        refreshAll();
      } catch (e) {
        err.textContent = e.message === "Undone." ? "" : e.message;
        submit.disabled = false; submit.textContent = "Try again";
        loadConns();
      }
    } },
      needsPass ? h("div", { class: "field" }, h("label", { for: id }, `Password for ${n.ssid}`), pass) :
        h("p", { class: "muted" }, "This network is open: anyone nearby can see unencrypted traffic. Sidecar's own pages stay encrypted."),
      err, h("div", { class: "row" }, submit,
        h("button", { type: "button", class: "ghost small", onclick: () => toggleJoin(li, n, btn) }, "Cancel")));
    li.append(form);
    btn.setAttribute("aria-expanded", "true");
    openJoin = { form, btn };
    (pass || submit).focus();
  }

  // ---- Tailscale
  let lastAuthUrl = null;
  async function loadTs() {
    tsBtn.disabled = true;
    try {
      const s = await api("GET", "/api/tailscale");
      const [label, cls] = TS_STATE[s.backend_state] || [s.backend_state || "Unknown", "warn"];
      const parts = [h("p", { class: cls }, icon({ ok: "circle-check", warn: "triangle-alert" }[cls] || "circle-x"), ` ${label}`)];
      // A sign-in link from the status, or from the last "connect" or server switch.
      const authUrl = s.auth_url || (s.backend_state === "NeedsLogin" ? lastAuthUrl : null);
      if (authUrl && /^https:\/\//.test(authUrl)) {
        parts.push(h("p", {}, h("a", { href: authUrl, target: "_blank", rel: "noopener noreferrer" }, "Sign in to finish connecting")));
      }
      const dl = h("dl", { class: "facts" });
      if (s.tailnet) dl.append(...fact("waypoints", "Tailnet", s.tailnet));
      if (s.this_device) {
        dl.append(...fact("cpu", "This device", s.this_device.dns_name || s.this_device.hostname));
        if (s.this_device.ips.length) dl.append(...fact("hash", "Address", s.this_device.ips[0]));
      }
      if (dl.childElementCount) parts.push(dl);
      parts.push(tailscaleActions(s));
      const devices = s.peers.length ? [h("h3", {}, icon("monitor-smartphone"), `Devices · ${s.peers.filter((p) => p.online).length} online`),
        h("ul", { class: "list" }, s.peers.map((p) => h("li", {},
          h("span", { class: "name" }, icon(OS_ICON[p.os.toLowerCase()] || "monitor-smartphone"), p.hostname),
          h("span", { class: `meta ${p.online ? "ok" : ""}` }, `${p.os} · ${p.ips[0] || ""} · ${p.online ? "online" : "offline"}`))))] : null;
      ts.replaceChildren(devices ? subgrid(parts, devices) : h("div", {}, parts));
    } catch (e) {
      ts.replaceChildren(errorBox(e));
    } finally { tsBtn.disabled = false; }
  }

  function tailscaleActions(s) {
    const running = s.backend_state === "Running";
    const btn = h("button", { type: "button", class: "ghost small" }, icon(running ? "unplug" : "plug"), running ? "Disconnect" : "Connect");
    btn.addEventListener("click", async () => {
      btn.disabled = true;
      try {
        if (running) {
          await runChange(() => api("POST", "/api/net/tailscale/down"));
        } else {
          const r = await api("POST", "/api/net/tailscale/up");
          if (r && r.auth_url) { lastAuthUrl = r.auth_url; toast("Open the sign-in link to finish connecting."); }
        }
      } catch (e) {
        if (e.status === 404 || e.status === 405) toast("This Sidecar can't change Tailscale from here yet.");
        else if (e.message !== "Undone.") toast(e.message);
      }
      loadTs(); loadConns();
    });
    const row = h("div", { class: "row" }, btn);
    row.style.margin = "var(--sc-space-3) 0 var(--sc-space-1)";
    return h("div", {}, row, headscaleForm());
  }

  // Tailscale's client can sign in to a self-hosted Headscale server instead.
  function headscaleForm() {
    const details = fold("ts-headscale", "server", "Use your own server (Headscale)");
    const server = h("input", { type: "text", id: "hs-url", placeholder: "https://headscale.example.com", autocomplete: "off", spellcheck: "false" });
    const key = h("input", { type: "password", id: "hs-key", autocomplete: "off" });
    const err = h("div", { class: "error-text", role: "alert" });
    const go = h("button", { type: "submit", class: "small" }, icon("arrow-right-left"), "Switch server");
    const back = h("button", { type: "button", class: "ghost small" }, icon("arrow-left"), "Back to Tailscale's servers");
    async function switchTo(loginServer, authKey, button) {
      // Switching signs out of the current server; ask once by arming the button.
      if (button.dataset.armed !== "1") {
        button.dataset.armed = "1";
        const label = [...button.childNodes];
        relabel(button, "triangle-alert", "This signs out of the current server. Click again");
        setTimeout(() => { button.dataset.armed = ""; button.replaceChildren(...label); }, 5000);
        return;
      }
      button.dataset.armed = "";
      button.disabled = true;
      err.textContent = "";
      try {
        const r = await api("POST", "/api/net/tailscale/up", authKey ? { login_server: loginServer, auth_key: authKey } : { login_server: loginServer });
        key.value = "";
        lastAuthUrl = r.auth_url || null;
        toast(r.auth_url ? "Open the sign-in link to finish connecting." : `Tailscale: ${r.backend_state}`);
        loadTs(); loadConns();
      } catch (e) { err.textContent = e.message; button.disabled = false; }
    }
    back.addEventListener("click", () => switchTo("https://controlplane.tailscale.com", null, back));
    details.append(h("form", { onsubmit: (ev) => {
      ev.preventDefault();
      const url = server.value.trim();
      if (!/^https:\/\/[^\s/]+/.test(url)) { err.textContent = "Enter the server's https:// address."; server.focus(); return; }
      switchTo(url, key.value, go);
    } },
      h("div", { class: "field" }, h("label", { for: "hs-url" }, "Server address"), server),
      h("div", { class: "field" }, h("label", { for: "hs-key" }, "Pre-auth key (optional)"), key,
        h("div", { class: "hint" }, "Without a key, you get a sign-in link.")),
      err, h("div", { class: "row" }, go, back)));
    return details;
  }

  scanBtn.addEventListener("click", () => loadWifi(true));
  tsBtn.addEventListener("click", loadTs);
  refreshAll();
}
