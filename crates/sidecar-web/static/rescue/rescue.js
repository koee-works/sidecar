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

/** An icon from icons.svg beside this page (design/icons.json, "rescue"). */
function icon(name) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("class", "icon");
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(ns, "use");
  use.setAttribute("href", `icons.svg#${name}`);
  svg.append(use);
  return svg;
}

/** A card with an icon beside its title, and an optional control at the end of that line. */
function card(iconName, title, ...content) {
  return h("section", { class: "card" }, h("div", { class: "card-head" }, h("h2", {}, icon(iconName), title)), ...content);
}

function callout(kind, iconName, role, text) {
  return h("div", { class: `callout ${kind}`, role }, icon(iconName), h("span", {}, text));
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
let running = null; // the command being sent, so its button can show a spinner
let networks = null;
let confirming = null; // "restart" | "shutdown"
let errorText = "";

async function run(command) {
  if (busy) return;
  busy = true; running = JSON.stringify(command); errorText = ""; render();
  try {
    last = await transport.send(command);
    // The Status and Wi-Fi cards already show these answers.
    if (last.ok && (command.cmd === "status" || command.cmd === "wifi_list")) last.message = "";
    if (command.cmd === "wifi_list") networks = last.networks || [];
    if (command.cmd === "join_wifi") networks = null;
  } catch (e) {
    errorText = e.message || String(e);
  } finally {
    busy = false; running = null; confirming = null; render();
  }
}

const CONNECTIVITY = { full: ["Working", "ok"], limited: ["Limited", "warn"], portal: ["Needs a sign-in page", "warn"], none: ["No internet", "bad"], unknown: ["Connected", "ok"] };

function stateCard() {
  const s = last && last.state;
  if (!s) return null;
  const [label, cls] = s.internet ? (CONNECTIVITY[s.connectivity] || CONNECTIVITY.unknown) : ["Offline", "bad"]; // "unknown": the internet check is off
  const fact = (iconName, name, value, kind = "") => h("div", {}, h("dt", {}, icon(iconName), name), h("dd", { class: kind }, value));
  const el = card("activity", "Status",
    h("dl", {},
      fact("globe", "Internet", s.internet ? `${label} via ${s.internet}` : label, cls),
      fact(s.sleeping ? "moon" : "sun", "Power", s.sleeping ? "Asleep" : "Awake", s.sleeping ? "warn" : "ok"),
      fact("radio-tower", "Rescue hotspot", s.hotspot ? "On" : "Off"),
      fact("smartphone", "Phone internet", s.phone_internet ? "In use" : "Not used"),
      s.pending_change ? fact("triangle-alert", "Network change", "Not confirmed", "warn") : null));
  el.querySelector(".card-head").append(button("Refresh", "refresh-cw", { cmd: "status" }, "soft small"));
  return el;
}

function button(label, iconName, command, cls = "soft") {
  const mine = running === JSON.stringify(command);
  return h("button", { type: "button", class: cls, disabled: busy, "aria-busy": mine ? "true" : null, onclick: () => run(command) },
    icon(mine ? "loader-circle" : iconName), label);
}

function actionsCard() {
  const s = (last && last.state) || {};
  return card("life-buoy", "Fix the connection",
    h("div", { class: "actions" },
      button("Reconnect the network", "rotate-ccw", { cmd: "refresh" }, ""),
      s.pending_change ? button("Undo last change", "undo-2", { cmd: "undo" }) : null,
      button("Join Wi-Fi…", "wifi", { cmd: "wifi_list" }),
      transport === bleTransport
        ? button(s.phone_internet ? "Stop using my phone's internet" : "Use my phone's internet", "smartphone", { cmd: "phone_internet", on: !s.phone_internet })
        : null,
      button(s.hotspot ? "Turn off rescue hotspot" : "Turn on rescue hotspot", "radio-tower", { cmd: "hotspot", on: !s.hotspot })));
}

function joinForm(n) {
  const pw = h("input", { id: "wifi-password", type: "password", autocomplete: "off", required: true, minlength: "8", maxlength: "63" });
  return h("form", { onsubmit: (ev) => { ev.preventDefault(); run({ cmd: "join_wifi", ssid: n.ssid, passphrase: pw.value }); } },
    h("strong", {}, n.ssid),
    h("div", { class: "field" }, h("label", { for: "wifi-password" }, "Password"), pw),
    h("div", { class: "row" },
      h("button", { type: "submit" }, icon("wifi"), "Join"),
      h("button", { type: "button", class: "soft", onclick: render }, "Cancel")));
}

function wifiCard() {
  if (!networks) return null;
  const list = h("ul", { class: "nets" });
  if (!networks.length) list.append(h("li", { class: "muted" }, "No networks in range."));
  for (const n of networks) {
    const join = h("button", { type: "button", class: "soft small", disabled: busy, "aria-label": `Join ${n.ssid}`, onclick: () => {
      if (!n.secured) return run({ cmd: "join_wifi", ssid: n.ssid });
      // One password form at a time: put any other open one back first.
      const index = networks.indexOf(n);
      render();
      const li = document.querySelectorAll("ul.nets > li")[index];
      li.replaceChildren(joinForm(n));
      li.querySelector("input").focus();
    } }, "Join");
    list.append(h("li", {},
      icon(n.secured ? "lock" : "wifi"),
      h("div", { class: "net" }, h("strong", {}, n.ssid), h("span", { class: "caption" }, `${n.strength}% signal · ${n.secured ? "secured" : "open"}`)),
      join));
  }
  return card("wifi", "Wi-Fi in range",
    h("p", { class: "muted" }, "The Sidecar keeps the new network only if it reaches the internet. Otherwise it goes back. On the rescue hotspot, your phone disconnects while it switches."),
    list);
}

function powerCard() {
  const s = (last && last.state) || {};
  const ask = (what) => () => { confirming = what; render(); };
  if (confirming) {
    const restart = confirming === "restart";
    return card("power", restart ? "Restart the Sidecar?" : "Shut down the Sidecar?",
      h("p", { class: "muted" }, restart ? "It's back in about a minute. The vault stays locked until you unlock it." : "To turn it back on, unplug it and plug it in again."),
      h("div", { class: "row" },
        button(restart ? "Restart" : "Shut down", restart ? "rotate-ccw" : "power", { cmd: confirming }, restart ? "" : "soft danger"),
        h("button", { type: "button", class: "soft", disabled: busy, onclick: ask(null) }, "Cancel")));
  }
  return card("power", "Power",
    h("div", { class: "tiles" },
      s.sleeping ? button("Wake up", "sun", { cmd: "wake" }) : button("Sleep", "moon", { cmd: "sleep" }),
      h("button", { type: "button", class: "soft", disabled: busy, onclick: ask("restart") }, icon("rotate-ccw"), "Restart"),
      h("button", { type: "button", class: "soft danger", disabled: busy, onclick: ask("shutdown") }, icon("power"), "Shut down")));
}

function connectCard() {
  const step = (iconName, title, text) => h("li", {}, icon(iconName), h("div", {}, h("strong", {}, title), h("p", { class: "muted" }, text)));
  if (!bleTransport.supported()) {
    return card("bluetooth", "Bluetooth isn't available here",
      h("p", { class: "muted" }, "This browser can't reach the Sidecar over Bluetooth. Use one of these instead:"),
      h("ul", { class: "steps" },
        step("smartphone", "On Android", "Open this page in Chrome, at an address that starts with https."),
        step("radio-tower", "On an iPhone or anything else", "Join the Sidecar's rescue hotspot in your Wi-Fi settings, then open http://10.42.99.1.")));
  }
  return card("bluetooth", "Connect",
    h("ul", { class: "steps" },
      step("plug", "Start pairing on the dashboard", "First time only: go to Settings, Phone rescue, and choose Pair a phone."),
      step("smartphone", "Pick your Sidecar here", "Choose it from the list. The first time, Android asks for the passkey shown on the dashboard.")),
    h("div", { class: "actions" }, h("button", { type: "button", disabled: busy, "aria-busy": busy ? "true" : null, onclick: async () => {
      busy = true; errorText = ""; render();
      try { await bleTransport.connect(); busy = false; await run({ cmd: "status" }); return; }
      catch (e) { if (e && e.name !== "NotFoundError") errorText = e.message || String(e); }
      busy = false; render();
    } }, icon(busy ? "loader-circle" : "bluetooth"), busy ? "Connecting…" : "Connect to Sidecar")));
}

function render() {
  const app = document.getElementById("app");
  const parts = [];
  if (errorText) parts.push(callout("bad", "circle-x", "alert", errorText));
  if (last && last.message) parts.push(last.ok ? callout("ok", "circle-check", "status", last.message) : callout("bad", "circle-x", "status", last.message));
  if (!transport.ready) {
    parts.push(connectCard());
  } else {
    parts.push(stateCard(), wifiCard(), actionsCard(), powerCard());
    if (busy) parts.push(h("p", { class: "sr-only" }, "Working…"));
  }
  app.replaceChildren(...parts.filter(Boolean));
}

document.addEventListener("DOMContentLoaded", () => {
  render();
  if (transport === httpTransport) run({ cmd: "status" });
});
