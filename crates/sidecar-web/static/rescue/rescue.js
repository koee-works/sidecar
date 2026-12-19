// Sidecar rescue controls, shared by two pages:
// - hotspot.html, served by the Sidecar on its rescue hotspot: commands go over HTTP.
// - remote.html, the Bluetooth remote: commands go over Web Bluetooth to a paired Sidecar.
//   It's static, so it can be opened from the dashboard or hosted anywhere.
//
// Only the closed list of rescue commands exists on the other end. Text from the Sidecar
// (network names, messages) is only ever set with textContent.
"use strict";

const SERVICE = "8f3c0a10-6b1e-4d6a-9a52-51dec0a00001";
const COMMAND = "8f3c0a10-6b1e-4d6a-9a52-51dec0a00002";
const STATE = "8f3c0a10-6b1e-4d6a-9a52-51dec0a00003";

function h(tag, attrs = {}, ...children) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") n.className = v;
    else if (k.startsWith("on")) n.addEventListener(k.slice(2), v);
    else if (v === true) n.setAttribute(k, "");
    else n.setAttribute(k, v);
  }
  for (const c of children.flat()) if (c !== null && c !== undefined && c !== false) n.append(c);
  return n;
}

// ------------------------------------------------------------------ transports

/** Commands over HTTP, on the rescue hotspot. */
const httpTransport = {
  ready: true,
  async send(command) {
    let res;
    try {
      res = await fetch("cmd", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(command) });
    } catch {
      throw new Error("The Sidecar isn't answering. Check you're still on its rescue hotspot.");
    }
    const data = await res.json().catch(() => null);
    if (!res.ok) throw new Error((data && data.error) || `The Sidecar refused that (${res.status}).`);
    return data;
  },
};

/** Commands over Bluetooth Low Energy (Web Bluetooth, Chrome on Android). */
const bleTransport = {
  ready: false,
  device: null, cmd: null, state: null, waiting: null,
  supported() { return !!(navigator.bluetooth && window.isSecureContext); },
  async connect() {
    if (!this.device) {
      this.device = await navigator.bluetooth.requestDevice({ filters: [{ services: [SERVICE] }] });
      this.device.addEventListener("gattserverdisconnected", () => { this.ready = false; render(); });
    }
    const server = await this.device.gatt.connect();
    const svc = await server.getPrimaryService(SERVICE);
    this.cmd = await svc.getCharacteristic(COMMAND);
    this.state = await svc.getCharacteristic(STATE);
    // Subscribing needs an encrypted link: on first use Android asks for the passkey shown
    // on the Sidecar dashboard.
    await this.state.startNotifications();
    this.state.addEventListener("characteristicvaluechanged", (ev) => {
      const w = this.waiting;
      this.waiting = null;
      if (w) w(ev.target.value);
    });
    this.ready = true;
  },
  async send(command) {
    if (!this.ready) await this.connect();
    const reply = new Promise((resolve) => {
      this.waiting = resolve;
      setTimeout(() => { if (this.waiting === resolve) { this.waiting = null; resolve(null); } }, 60000);
    });
    await this.cmd.writeValueWithResponse(new TextEncoder().encode(JSON.stringify(command)));
    let value = await reply;
    if (!value) value = await this.state.readValue(); // no notification: read it instead
    return JSON.parse(new TextDecoder().decode(value));
  },
};

const transport = document.body.dataset.transport === "ble" ? bleTransport : httpTransport;

// ------------------------------------------------------------------ state and actions

let last = null; // last reply
let busy = false;
let networks = null;
let confirming = null; // "restart" | "shutdown"
let errorText = "";

async function run(command) {
  if (busy) return;
  busy = true; errorText = ""; render();
  try {
    last = await transport.send(command);
    if (command.cmd === "wifi_list") networks = last.networks || [];
    if (command.cmd === "join_wifi") networks = null;
  } catch (e) {
    errorText = e.message || String(e);
  } finally {
    busy = false; confirming = null; render();
  }
}

const CONNECTIVITY = { full: ["Working", "ok"], limited: ["Limited", "warn"], portal: ["Needs a sign-in page", "warn"], none: ["No internet", "bad"], unknown: ["Connected", "ok"] };

function stateCard() {
  const s = last && last.state;
  if (!s) return null;
  const [label, cls] = s.internet ? (CONNECTIVITY[s.connectivity] || CONNECTIVITY.unknown) : ["Offline", "bad"]; // "unknown": the internet check is off
  return h("section", { class: "card" },
    h("h2", {}, "Status"),
    h("dl", {},
      h("dt", {}, "Internet"), h("dd", { class: cls }, s.internet ? `${label} via ${s.internet}` : label),
      h("dt", {}, "Power"), h("dd", { class: s.sleeping ? "warn" : "ok" }, s.sleeping ? "Asleep" : "Awake"),
      h("dt", {}, "Rescue hotspot"), h("dd", {}, s.hotspot ? "On" : "Off"),
      h("dt", {}, "Phone internet"), h("dd", {}, s.phone_internet ? "In use" : "Not used"),
      s.pending_change ? [h("dt", {}, "Change"), h("dd", { class: "warn" }, "A network change is waiting")] : null));
}

function button(label, command, cls = "") {
  return h("button", { type: "button", class: cls, disabled: busy, onclick: () => run(command) }, label);
}

function actionsCard() {
  const s = (last && last.state) || {};
  const grid = h("div", { class: "grid" },
    button("Refresh network", { cmd: "refresh" }),
    button("Check status", { cmd: "status" }, "ghost"),
    s.pending_change ? button("Undo last change", { cmd: "undo" }, "ghost") : null,
    button("Join Wi-Fi…", { cmd: "wifi_list" }, "ghost"),
    transport === bleTransport
      ? button(s.phone_internet ? "Stop using my phone's internet" : "Use my phone's internet", { cmd: "phone_internet", on: !s.phone_internet }, "ghost")
      : null,
    button(s.hotspot ? "Turn off rescue hotspot" : "Turn on rescue hotspot", { cmd: "hotspot", on: !s.hotspot }, "ghost"));
  return h("section", { class: "card" }, h("h2", {}, "Fix the connection"), grid);
}

function wifiCard() {
  if (!networks) return null;
  const list = h("ul", { class: "nets" });
  if (!networks.length) list.append(h("li", { class: "muted" }, "No networks in range."));
  for (const n of networks) {
    const join = h("button", { type: "button", class: "ghost", disabled: busy, onclick: () => {
      const li = join.closest("li");
      if (!n.secured) return run({ cmd: "join_wifi", ssid: n.ssid });
      const pw = h("input", { type: "password", autocomplete: "off", minlength: "8", maxlength: "63", "aria-label": `Password for ${n.ssid}` });
      li.replaceChildren(h("div", { style: null }, h("strong", {}, n.ssid), h("label", {}, "Password"), pw,
        h("div", { class: "row" },
          h("button", { type: "button", onclick: () => run({ cmd: "join_wifi", ssid: n.ssid, passphrase: pw.value }) }, "Join"),
          h("button", { type: "button", class: "ghost", onclick: render }, "Cancel"))));
      pw.focus();
    } }, "Join");
    list.append(h("li", {}, h("span", {}, h("strong", {}, n.ssid), h("span", { class: "muted" }, ` ${n.strength}%${n.secured ? " · secured" : " · open"}`)), join));
  }
  return h("section", { class: "card" }, h("h2", {}, "Wi-Fi in range"),
    h("p", { class: "muted" }, "The Sidecar keeps the new network only if it reaches the internet; otherwise it goes back. On the rescue hotspot, your phone disconnects while it switches."),
    list);
}

function powerCard() {
  const s = (last && last.state) || {};
  if (confirming) {
    const restart = confirming === "restart";
    return h("section", { class: "card" },
      h("h2", {}, restart ? "Restart the Sidecar?" : "Shut down the Sidecar?"),
      h("p", { class: "muted" }, restart ? "It's back in about a minute. The vault stays locked until you unlock it." : "To turn it back on, unplug it and plug it in again."),
      h("div", { class: "row" },
        button(restart ? "Restart" : "Shut down", { cmd: confirming }, restart ? "" : "danger"),
        h("button", { type: "button", class: "ghost", onclick: () => { confirming = null; render(); } }, "Cancel")));
  }
  return h("section", { class: "card" }, h("h2", {}, "Power"),
    h("div", { class: "grid" },
      button(s.sleeping ? "Wake up" : "Sleep", { cmd: s.sleeping ? "wake" : "sleep" }, "ghost"),
      h("button", { type: "button", class: "ghost", disabled: busy, onclick: () => { confirming = "restart"; render(); } }, "Restart"),
      h("button", { type: "button", class: "danger", disabled: busy, onclick: () => { confirming = "shutdown"; render(); } }, "Shut down")));
}

function connectCard() {
  if (!bleTransport.supported()) {
    return h("section", { class: "card" }, h("h2", {}, "Bluetooth isn't available here"),
      h("p", {}, "This page needs Chrome on Android (or another browser with Web Bluetooth), opened over HTTPS. On an iPhone, use the Sidecar's rescue hotspot instead: join its Wi-Fi and open http://10.42.99.1."));
  }
  return h("section", { class: "card" }, h("h2", {}, "Connect"),
    h("p", { class: "muted" }, "Pick your Sidecar from the list. The first time, Android asks for the passkey shown on the Sidecar dashboard."),
    h("div", { class: "row" }, h("button", { type: "button", disabled: busy, onclick: async () => {
      busy = true; errorText = ""; render();
      try { await bleTransport.connect(); busy = false; await run({ cmd: "status" }); return; }
      catch (e) { if (e && e.name !== "NotFoundError") errorText = e.message || String(e); }
      busy = false; render();
    } }, busy ? "Connecting…" : "Connect to Sidecar")));
}

function render() {
  const app = document.getElementById("app");
  const parts = [];
  if (errorText) parts.push(h("div", { class: "message bad", role: "alert" }, errorText));
  if (last && last.message) parts.push(h("div", { class: `message ${last.ok ? "" : "bad"}`, role: "status" }, last.message));
  if (!transport.ready) {
    parts.push(connectCard());
  } else {
    parts.push(stateCard(), wifiCard(), actionsCard(), powerCard());
    if (busy) parts.push(h("p", { class: "muted" }, "Working…"));
  }
  app.replaceChildren(...parts.filter(Boolean));
}

document.addEventListener("DOMContentLoaded", () => {
  render();
  if (transport === httpTransport) run({ cmd: "status" });
});
