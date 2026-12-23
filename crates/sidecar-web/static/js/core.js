// Sidecar dashboard. Plain JavaScript, no build step, no third-party code.
//
// Safety rule: text from the network (SSIDs, note titles, device names) is only ever set
// with textContent. The one exception is the markdown preview, whose HTML the server has
// already sanitised; the page's Content-Security-Policy blocks inline scripts as well.
//
// Small shared helpers: building DOM nodes, icons, calling the API, toasts.

import { vault } from "./vault.js";

export const $ = (sel, root = document) => root.querySelector(sel);

export function h(tag, attrs = {}, ...children) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") n.className = v;
    else if (k.startsWith("on")) n.addEventListener(k.slice(2), v);
    else if (v === true) n.setAttribute(k, "");
    else n.setAttribute(k, v);
  }
  for (const c of children.flat(Infinity)) if (c !== null && c !== undefined && c !== false) n.append(c);
  return n;
}

/** A Lucide icon from the bundled sprite (design/icons.json lists what's available). */
export function icon(name, cls = "") {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("class", `sc-icon ${cls}`.trim());
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(ns, "use");
  use.setAttribute("href", `/assets/icons.svg#${name}`);
  svg.append(use);
  return svg;
}

/** Changes a button's icon and text together (setting textContent would drop the icon). */
export function relabel(button, iconName, text) { button.replaceChildren(icon(iconName), text); }

export class ApiError extends Error {
  constructor(message, status, body) { super(message); this.status = status; this.body = body || {}; }
}

export async function api(method, url, body, signal) {
  const opts = { method, credentials: "same-origin", headers: {}, signal };
  if (body !== undefined) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  let res;
  try {
    res = await fetch(url, opts);
  } catch {
    if (signal && signal.aborted) throw new ApiError("Stopped.", 0, { code: "aborted" });
    throw new ApiError("Can't reach the Sidecar. Check the USB cable.", 0);
  }
  if (res.status === 401) {
    // Authelia session ended: reload so Caddy sends us to the sign-in page.
    location.reload();
    throw new ApiError("Signed out.", 401);
  }
  let data = null;
  if (res.status !== 204) { try { data = await res.json(); } catch { /* not JSON */ } }
  if (!res.ok) {
    if (data && data.code === "vault_locked") vault.set("locked");
    let msg = (data && data.error) || `The request failed (${res.status}).`;
    msg = msg.charAt(0).toUpperCase() + msg.slice(1);
    throw new ApiError(msg, res.status, data);
  }
  return data;
}

let toastTimer;
export function toast(msg) {
  const t = $("#toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.hidden = true; }, 3500);
}

export function timeAgo(ms) {
  const s = Math.round((Date.now() - ms) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(ms).toLocaleDateString();
}

/** A size in bytes as people read it: 1.2 GB. */
export function fmtSize(n) {
  if (n === null || n === undefined) return "";
  if (n < 1000) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n, i = -1;
  do { v /= 1000; i++; } while (v >= 1000 && i < units.length - 1);
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}

export function skeleton(lines = 3) {
  return h("div", { "aria-hidden": "true" }, Array.from({ length: lines }, () => h("div", { class: "skeleton" })));
}

export function errorBox(e) { return h("p", { class: "error" }, e.message || String(e)); }
