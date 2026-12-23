// Phone rescue card (Settings): Bluetooth remote, rescue hotspot, phone internet.

import { fact } from "./ui.js";
import { $, api, errorBox, h, icon, relabel, skeleton, toast } from "./core.js";

/**
 * The Bluetooth remote page, published from this repository to GitHub Pages so a phone can
 * open it over its own mobile data (.github/workflows/remote-page.yml). The dashboard also
 * serves a copy at /remote/ for testing.
 */
const REMOTE_URL = "https://koee-works.github.io/sidecar/remote/";

/**
 * Settings card for reaching the Sidecar from a phone when its network is broken: the
 * Bluetooth remote (pair phones, use a phone's internet) and the rescue Wi-Fi hotspot.
 */
export function rescueCard() {
  const body = h("div", {}, skeleton(3));
  let timer = null;
  let showPassword = false;

  const toggle = (id, ic, label, hint, checked, onchange) => {
    const box = h("input", { type: "checkbox", role: "switch", class: "sc-switch", id, checked: checked ? true : null });
    box.addEventListener("change", async () => {
      box.disabled = true;
      try { draw(await onchange(box.checked)); } catch (e) { box.checked = !box.checked; toast(e.message); }
      box.disabled = false;
    });
    return h("div", { class: "toggle" }, h("label", { class: "inline", for: id }, box, h("span", {}, icon(ic), label, h("span", { class: "hint" }, hint))));
  };
  const busyButton = (label, ic, cls, fn) => {
    const b = h("button", { type: "button", class: cls, onclick: async () => {
      b.disabled = true; b.setAttribute("aria-busy", "true");
      try { await fn(); } catch (e) { toast(e.message); }
      b.disabled = false; b.removeAttribute("aria-busy");
    } }, ic ? icon(ic) : null, label);
    return b;
  };
  const load = async () => draw(await api("GET", "/api/rescue"));

  function bluetoothPart(bt) {
    if (!bt.available) {
      return [h("h3", {}, icon("bluetooth"), "Bluetooth remote"),
        h("p", { class: "muted" }, "No Bluetooth adapter found. The Pi 4's built-in one appears once Bluetooth is running.")];
    }
    const phones = h("ul", { class: "list" });
    for (const d of bt.devices) {
      const tags = [d.connected ? h("span", { class: "tag ok" }, "Connected") : null,
        d.sharing_internet ? h("span", { class: "tag ok" }, "Sharing internet") : null];
      const share = d.can_share_internet
        ? busyButton(d.sharing_internet ? "Stop using its internet" : "Use its internet", "globe", "ghost small", async () => {
          const r = await api("POST", "/api/rescue/command", { cmd: "phone_internet", on: !d.sharing_internet, address: d.address });
          toast(r.message); await load();
        })
        : null;
      const forget = busyButton("Forget", "x", "danger small", async () => {
        draw(await api("POST", "/api/rescue/forget", { address: d.address })); toast(`${d.name || d.address} forgotten.`);
      });
      phones.append(h("li", {}, h("div", { class: "name" }, icon("smartphone"), d.name || d.address, " ", ...tags),
        h("div", { class: "row" }, share, forget)));
    }
    if (!bt.devices.length) phones.append(h("li", { class: "muted" }, "No phones paired yet."));

    let pairing;
    if (bt.pairing_open) {
      pairing = h("div", { class: "confirm", role: "status" },
        h("strong", {}, bt.passkey ? `Type ${bt.passkey} on your phone` : "Waiting for your phone…"),
        h("p", { class: "muted" }, bt.passkey
          ? "Then confirm on the phone. This code only works for this pairing."
          : `On your Android phone, open the Sidecar remote in Chrome and tap Connect. ${bt.pairing_secs_left} seconds left.`),
        h("div", { class: "row" },
          h("a", { class: "button ghost", href: REMOTE_URL, target: "_blank", rel: "noopener" }, icon("external-link"), "Open the remote page"),
          busyButton("Stop pairing", "x", "ghost", async () => draw(await api("POST", "/api/rescue/pairing", { open: false })))));
    } else {
      pairing = h("div", { class: "row" },
        busyButton("Pair a phone", "bluetooth", "", async () => draw(await api("POST", "/api/rescue/pairing", { open: true }))),
        h("a", { class: "button ghost", href: REMOTE_URL, target: "_blank", rel: "noopener" }, icon("external-link"), "Remote page"));
    }
    return [
      h("h3", {}, icon("bluetooth"), "Bluetooth remote"),
      toggle("rescue-bt", "smartphone", "Let paired phones fix the network over Bluetooth",
        "Refresh or undo network changes, join Wi-Fi, use the phone's internet, sleep, restart. Phones can't see your notes or files.",
        bt.enabled, (on) => api("PUT", "/api/rescue/settings", { bluetooth: on })),
      phones, pairing];
  }

  function hotspotPart(hs) {
    const pw = h("code", {}, showPassword ? hs.password : "••••••••••••");
    return [
      h("h3", {}, icon("radio-tower"), "Rescue hotspot"),
      h("p", { class: "muted" }, `A Wi-Fi network the Sidecar makes itself. Join it from any phone and open ${hs.url} for the same controls.`),
      h("dl", { class: "facts" },
        fact("activity", "State", hs.active ? "On" : "Off", hs.active ? "ok" : ""),
        fact("wifi", "Network", hs.ssid),
        fact("key-round", "Password", [pw, " ",
          h("button", { type: "button", class: "ghost small", onclick: (ev) => { showPassword = !showPassword; pw.textContent = showPassword ? hs.password : "••••••••••••"; relabel(ev.currentTarget, showPassword ? "eye-off" : "eye", showPassword ? "Hide" : "Show"); } }, icon(showPassword ? "eye-off" : "eye"), showPassword ? "Hide" : "Show")])),
      toggle("rescue-auto", "timer", "Start it by itself after 2 minutes without internet",
        "It stops again once internet is back, or after 10 minutes nobody uses it. While it's on, Wi-Fi can't be used for internet.",
        hs.auto_start, (on) => api("PUT", "/api/rescue/settings", { auto_hotspot: on })),
      hs.needs_country
        ? h("div", { class: "sc-callout sc-callout--warn" }, icon("wifi-off"),
          h("span", {}, "Wi-Fi is off until you pick the country you're in. ", h("a", { href: "#/network" }, "Choose it on Network")))
        : h("div", { class: "row" }, busyButton(hs.active ? "Turn off" : "Turn on now", "radio-tower", hs.active ? "ghost" : "", async () => {
        const r = await api("POST", "/api/rescue/command", { cmd: "hotspot", on: !hs.active });
        toast(r.message); await load();
      }))];
  }

  function draw(r) {
    body.replaceChildren(...bluetoothPart(r.bluetooth), ...hotspotPart(r.hotspot));
    // Poll while pairing, to show the passkey and pick up the new phone.
    clearTimeout(timer);
    if (r.bluetooth.pairing_open) timer = setTimeout(() => load().catch(() => {}), 2000);
  }

  load().catch((e) => body.replaceChildren(errorBox(e)));
  const card = h("section", { class: "card rescue", "aria-labelledby": "r-title" },
    h("div", { class: "card-head" }, h("h2", { id: "r-title" }, icon("life-buoy"), "Phone rescue")), body);
  card.dispose = () => clearTimeout(timer);
  return card;
}
