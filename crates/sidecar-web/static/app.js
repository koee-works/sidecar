// Sidecar dashboard. Plain JavaScript, no build step, no third-party code.
//
// Safety rule: text from the network (SSIDs, note titles, device names) is only ever set
// with textContent. The one exception is the markdown preview, whose HTML the server has
// already sanitised; the page's Content-Security-Policy blocks inline scripts as well.
"use strict";

// ------------------------------------------------------------------ helpers

const $ = (sel, root = document) => root.querySelector(sel);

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

class ApiError extends Error {
  constructor(message, status, body) { super(message); this.status = status; this.body = body || {}; }
}

async function api(method, url, body) {
  const opts = { method, credentials: "same-origin", headers: {} };
  if (body !== undefined) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  let res;
  try {
    res = await fetch(url, opts);
  } catch {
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
function toast(msg) {
  const t = $("#toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.hidden = true; }, 3500);
}

function timeAgo(ms) {
  const s = Math.round((Date.now() - ms) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)} min ago`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ago`;
  return new Date(ms).toLocaleDateString();
}

function skeleton(lines = 3) {
  return h("div", { "aria-hidden": "true" }, Array.from({ length: lines }, () => h("div", { class: "skeleton" })));
}

function errorBox(e) { return h("p", { class: "error" }, e.message || String(e)); }

// ------------------------------------------------------------------ vault state

const vault = {
  state: null, // "uninitialized" | "locked" | "unlocked"
  idleMinutes: 30,
  listeners: new Set(),
  set(state) {
    if (state === this.state) return;
    this.state = state;
    $("#lock-btn").hidden = state !== "unlocked";
    for (const fn of this.listeners) fn(state);
  },
  async refresh() {
    const v = await api("GET", "/api/vault");
    this.idleMinutes = v.idle_lock_minutes;
    this.set(v.state);
  },
};

/** Renders the setup or unlock form. Calls onOpen() once the vault is unlocked. */
function vaultGate(onOpen) {
  const creating = vault.state === "uninitialized";
  const err = h("div", { class: "error-text", role: "alert" });
  const pass = h("input", { type: "password", id: "vault-pass", autocomplete: creating ? "new-password" : "current-password", required: true });
  const fields = [
    h("div", { class: "field" },
      h("label", { for: "vault-pass" }, creating ? "Choose a vault passphrase" : "Vault passphrase"),
      pass,
      creating ? h("div", { class: "hint" }, "At least 12 characters. It encrypts your notes on the Sidecar, and it can't be recovered if you forget it.") : null),
  ];
  let again = null;
  if (creating) {
    again = h("input", { type: "password", id: "vault-pass2", autocomplete: "new-password", required: true });
    fields.push(h("div", { class: "field" }, h("label", { for: "vault-pass2" }, "Type it again"), again));
  }
  const submit = h("button", { type: "submit" }, creating ? "Create vault" : "Unlock");
  const form = h("form", {
    onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (creating) {
        if (pass.value.length < 12) { err.textContent = "Use at least 12 characters."; pass.focus(); return; }
        if (pass.value !== again.value) { err.textContent = "The two passphrases don't match."; again.focus(); return; }
      }
      submit.disabled = true;
      submit.textContent = creating ? "Creating…" : "Unlocking…";
      try {
        await api("POST", creating ? "/api/vault/setup" : "/api/vault/unlock", { passphrase: pass.value });
        pass.value = ""; if (again) again.value = "";
        vault.set("unlocked");
        onOpen();
      } catch (e) {
        err.textContent = e.message;
        submit.disabled = false;
        submit.textContent = creating ? "Create vault" : "Unlock";
        pass.select();
      }
    },
  }, fields, err, h("div", { class: "row" }, submit));

  const view = h("div", { class: "gate" },
    h("div", { class: "card" },
      h("h1", {}, creating ? "Set up your vault" : "Vault locked"),
      h("p", { class: "muted" }, creating
        ? "Notes and other app data are stored encrypted. Pick a passphrase to create the vault."
        : `Notes are encrypted. Unlock the vault to open them. It locks again after ${vault.idleMinutes} minutes without use.`),
      form));
  setTimeout(() => pass.focus(), 0);
  return view;
}

// ------------------------------------------------------------------ router

const routes = { home: renderHome, notes: renderNotes, network: renderNetwork, settings: renderSettings };
let cleanup = null;

function currentRoute() {
  const m = location.hash.match(/^#\/([a-z]*)/);
  const name = (m && m[1]) || "home";
  return routes[name] ? name : "home";
}

async function navigate() {
  if (cleanup) { try { await cleanup(); } catch { /* ignore */ } cleanup = null; }
  const name = currentRoute();
  for (const a of document.querySelectorAll("nav a")) {
    if (a.dataset.route === name) a.setAttribute("aria-current", "page"); else a.removeAttribute("aria-current");
  }
  const main = $("#main");
  main.replaceChildren();
  document.title = name === "home" ? "Sidecar" : `${name[0].toUpperCase()}${name.slice(1)} · Sidecar`;
  cleanup = routes[name](main) || null;
}

// ------------------------------------------------------------------ home

const TS_STATE = {
  Running: ["Connected", "ok"], NeedsLogin: ["Needs sign-in", "warn"],
  NeedsMachineAuth: ["Waiting for approval", "warn"], Stopped: ["Stopped", "warn"],
  Starting: ["Starting", "warn"], NoState: ["Not set up", "bad"],
};
const KIND = { wifi: "Wi-Fi", ethernet: "Ethernet", usb_host: "Computer (USB)", vpn: "VPN", other: "Other" };

function statusTile(label) {
  const value = h("div", { class: "value muted" }, "…");
  return { el: h("div", { class: "status" }, h("div", { class: "label" }, label), value), value };
}
function setStatus(t, text, cls) { t.value.textContent = text; t.value.className = `value ${cls || ""}`; }

function renderHome(main) {
  const internet = statusTile("Internet");
  const tailscale = statusTile("Home network (Tailscale)");
  const vaultTile = statusTile("Vault");
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Home"), h("p", { class: "muted" }, "Your Sidecar at a glance."))),
    h("div", { class: "status-strip" }, internet.el, tailscale.el, vaultTile.el),
    h("h3", {}, "Apps"),
    h("div", { class: "tiles" },
      h("a", { class: "tile", href: "#/notes" }, h("strong", {}, "Notes"), h("span", {}, "Encrypted markdown notes")),
      h("a", { class: "tile", href: "#/network" }, h("strong", {}, "Network"), h("span", {}, "Wi-Fi, USB link and Tailscale")),
      h("a", { class: "tile", href: "#/settings" }, h("strong", {}, "Settings"), h("span", {}, "Vault and account")))));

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
  return () => vault.listeners.delete(showVault);
}

// ------------------------------------------------------------------ notes

function renderNotes(main) {
  const page = h("div", { class: "page" });
  main.append(page);
  let editor = null;
  let shown = null; // vault state the page currently shows

  const show = () => {
    // The vault state can be reported twice (refresh, then listener): render once per state.
    if (shown === vault.state) return;
    shown = vault.state;
    if (editor) { editor.destroy(); editor = null; }
    page.replaceChildren();
    if (vault.state !== "unlocked") {
      page.append(vaultGate(show));
    } else {
      editor = notesApp(page);
    }
  };
  const onVault = () => show();

  page.append(skeleton(4));
  vault.refresh().then(show).catch((e) => page.replaceChildren(errorBox(e)));
  vault.listeners.add(onVault);
  return async () => {
    vault.listeners.delete(onVault);
    if (editor) { await editor.flush(); editor.destroy(); }
  };
}

function notesApp(root) {
  let notes = [];
  let current = null;     // the note as last saved on the server
  let dirty = false;
  let saving = null;      // promise of the save in flight
  let saveTimer = null;
  let mode = "edit";
  let filter = "";

  const search = h("input", { type: "search", placeholder: "Search notes", "aria-label": "Search notes" });
  const newBtn = h("button", { type: "button", class: "small" }, "New note");
  const list = h("ul", { class: "notes-list", "aria-label": "Notes" });
  const side = h("div", { class: "notes-side" }, h("div", { class: "tools" }, search, newBtn), list);
  const editorPane = h("section", { class: "editor", "aria-label": "Editor" });
  root.append(h("div", { class: "notes" }, side, editorPane));

  function renderList() {
    const q = filter.trim().toLowerCase();
    const shown = q ? notes.filter((n) => (n.title + " " + n.preview).toLowerCase().includes(q)) : notes;
    list.replaceChildren(...shown.map((n) => h("li", {},
      h("button", {
        type: "button", "aria-current": current && current.id === n.id ? "true" : "false",
        onclick: () => open(n.id),
      },
        h("div", { class: "t" }, n.title || "Untitled"),
        h("div", { class: "p" }, n.preview ? `${timeAgo(n.updated)} · ${n.preview}` : timeAgo(n.updated))))));
    if (!shown.length) {
      list.append(h("li", { class: "empty", style: undefined },
        h("div", { class: "p" }, q ? "No notes match." : "No notes yet. Start one with New note.")));
    }
  }

  function emptyEditor() {
    editorPane.replaceChildren(h("div", { class: "empty-editor" },
      h("p", {}, notes.length ? "Pick a note, or start a new one." : "Your notes live here, encrypted on the Sidecar."),
      h("button", { type: "button", onclick: createNote }, "New note")));
  }

  const saveState = h("span", { class: "save-state", "aria-live": "polite" });
  const title = h("input", { type: "text", class: "title", placeholder: "Untitled", "aria-label": "Title", maxlength: "200" });
  const body = h("textarea", { class: "body", "aria-label": "Note text", placeholder: "Write in markdown…", spellcheck: "true" });
  const preview = h("div", { class: "prose" });
  const editBtn = h("button", { type: "button", "aria-pressed": "true", onclick: () => setMode("edit") }, "Edit");
  const previewBtn = h("button", { type: "button", "aria-pressed": "false", onclick: () => setMode("preview") }, "Preview");
  const deleteBtn = h("button", { type: "button", class: "danger small", onclick: deleteNote }, "Delete");
  const banner = h("div");

  function editorView() {
    editorPane.replaceChildren(
      h("div", { class: "editor-bar" }, saveState,
        h("div", { class: "segmented", role: "group", "aria-label": "View" }, editBtn, previewBtn), deleteBtn),
      banner, title, mode === "edit" ? body : preview);
  }

  async function setMode(m) {
    mode = m;
    editBtn.setAttribute("aria-pressed", String(m === "edit"));
    previewBtn.setAttribute("aria-pressed", String(m === "preview"));
    if (m === "preview") {
      preview.replaceChildren(h("p", { class: "muted" }, "Rendering…"));
      try {
        const r = await api("POST", "/api/markdown", { text: body.value });
        preview.innerHTML = r.html; // sanitised by the server
        if (!body.value.trim()) preview.replaceChildren(h("p", { class: "muted" }, "Nothing to preview yet."));
      } catch (e) { preview.replaceChildren(errorBox(e)); }
    }
    editorView();
    if (m === "edit") body.focus();
  }

  function markDirty() {
    dirty = true;
    saveState.textContent = "Unsaved changes";
    clearTimeout(saveTimer);
    saveTimer = setTimeout(save, 800);
  }
  title.addEventListener("input", markDirty);
  body.addEventListener("input", markDirty);

  async function save() {
    clearTimeout(saveTimer);
    if (!current || !dirty) return;
    if (saving) { await saving; if (!dirty) return; }
    dirty = false;
    saveState.textContent = "Saving…";
    const payload = { title: title.value, body: body.value, base_updated: current.updated };
    saving = api("PUT", `/api/notes/${current.id}`, payload).then((n) => {
      current = n;
      saveState.textContent = "Saved";
      const i = notes.findIndex((x) => x.id === n.id);
      const summary = { id: n.id, title: n.title, preview: firstLine(n.body), updated: n.updated };
      if (i >= 0) notes.splice(i, 1);
      notes.unshift(summary);
      renderList();
    }).catch((e) => {
      dirty = true;
      if (e.status === 409) showConflict(e.body.note);
      else if (e.status === 423) saveState.textContent = "Vault locked. Changes not saved.";
      else { saveState.textContent = "Not saved"; toast(e.message); }
    }).finally(() => { saving = null; });
    await saving;
  }

  function showConflict(latest) {
    saveState.textContent = "Not saved";
    banner.replaceChildren(h("div", { class: "banner", role: "alert" },
      "This note was changed in another window since you opened it.",
      h("div", { class: "row" },
        h("button", { type: "button", class: "small", onclick: () => { banner.replaceChildren(); load(latest); } }, "Load their version"),
        h("button", { type: "button", class: "ghost small", onclick: () => {
          banner.replaceChildren(); current = latest; dirty = true; save();
        } }, "Keep mine"))));
  }

  function load(n) {
    current = n;
    dirty = false;
    title.value = n.title;
    body.value = n.body;
    saveState.textContent = `Edited ${timeAgo(n.updated)}`;
    banner.replaceChildren();
    editorView();
    renderList();
  }

  async function open(id) {
    if (current && current.id === id) return;
    await save();
    try {
      load(await api("GET", `/api/notes/${id}`));
      setMode(mode);
    } catch (e) { toast(e.message); }
  }

  async function createNote() {
    await save();
    try {
      const n = await api("POST", "/api/notes", { title: "", body: "" });
      notes.unshift({ id: n.id, title: n.title, preview: "", updated: n.updated });
      load(n);
      await setMode("edit");
      title.focus();
    } catch (e) { toast(e.message); }
  }

  async function deleteNote() {
    if (!current) return;
    const name = current.title || "Untitled";
    // Two-step confirm inside the page instead of a browser dialog.
    if (deleteBtn.dataset.armed !== "1") {
      deleteBtn.dataset.armed = "1";
      deleteBtn.textContent = `Delete “${name.length > 24 ? name.slice(0, 24) + "…" : name}”?`;
      setTimeout(() => { deleteBtn.dataset.armed = ""; deleteBtn.textContent = "Delete"; }, 4000);
      return;
    }
    deleteBtn.dataset.armed = "";
    deleteBtn.textContent = "Delete";
    clearTimeout(saveTimer);
    dirty = false;
    try {
      await api("DELETE", `/api/notes/${current.id}`);
      notes = notes.filter((n) => n.id !== current.id);
      current = null;
      renderList();
      emptyEditor();
      toast(`Deleted “${name}”.`);
    } catch (e) { toast(e.message); }
  }

  newBtn.addEventListener("click", createNote);
  search.addEventListener("input", () => { filter = search.value; renderList(); });

  const onKey = (ev) => {
    if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "s") { ev.preventDefault(); save(); }
  };
  const onUnload = (ev) => { if (dirty) { save(); ev.preventDefault(); } };
  document.addEventListener("keydown", onKey);
  window.addEventListener("beforeunload", onUnload);

  list.append(h("li", {}, skeleton(3)));
  emptyEditor();
  api("GET", "/api/notes").then((r) => {
    notes = r.notes;
    renderList();
    emptyEditor();
    if (notes.length) open(notes[0].id);
  }).catch((e) => { list.replaceChildren(h("li", {}, errorBox(e))); });

  return {
    flush: save,
    destroy() {
      clearTimeout(saveTimer);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("beforeunload", onUnload);
    },
  };
}

function firstLine(body) {
  const line = body.split("\n").map((l) => l.trim().replace(/^[#>*\-\s]+/, "").trim()).find((l) => l) || "";
  return line.length > 120 ? line.slice(0, 120) + "…" : line;
}

// ------------------------------------------------------------------ network

const SECURITY = { open: "Open", owe: "Enhanced open", wep: "WEP", wpa: "WPA", wpa2: "WPA2", wpa3: "WPA3", enterprise: "Enterprise" };
function band(mhz) { return mhz >= 5925 ? "6 GHz" : mhz >= 4900 ? "5 GHz" : mhz ? "2.4 GHz" : ""; }

function renderNetwork(main) {
  const conns = h("div", {}, skeleton(3));
  const wifi = h("div", { "aria-live": "polite" }, skeleton(4));
  const ts = h("div", { "aria-live": "polite" }, skeleton(3));
  const scanBtn = h("button", { type: "button", class: "ghost small" }, "Scan again");
  const tsBtn = h("button", { type: "button", class: "ghost small" }, "Refresh");

  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Network"),
      h("p", { class: "muted" }, "How the Sidecar reaches the internet and your home network."))),
    h("div", { class: "grid" },
      h("section", { class: "card", "aria-labelledby": "c-title" },
        h("div", { class: "card-head" }, h("h2", { id: "c-title" }, "Connections")), conns),
      h("section", { class: "card", "aria-labelledby": "t-title" },
        h("div", { class: "card-head" }, h("h2", { id: "t-title" }, "Tailscale"), tsBtn), ts),
      h("section", { class: "card", "aria-labelledby": "w-title" },
        h("div", { class: "card-head" }, h("h2", { id: "w-title" }, "Wi-Fi networks"), scanBtn), wifi))));

  async function loadConns() {
    try {
      const n = await api("GET", "/api/network");
      if (!n.interfaces.length) { conns.replaceChildren(h("p", { class: "empty" }, "No network interfaces found.")); return; }
      conns.replaceChildren(h("ul", { class: "list" }, n.interfaces.map((i) => {
        const up = i.state === "connected";
        const name = h("span", { class: "name" }, KIND[i.kind] || i.kind, h("span", { class: "meta" }, `  ${i.name}`));
        if (i.name === n.primary) name.append(h("span", { class: "tag ok" }, "Internet"));
        const detail = up ? [i.connection, i.ipv4[0]].filter(Boolean).join(" · ") : i.state;
        return h("li", {}, name, h("span", { class: `meta ${up ? "" : "muted"}` }, detail));
      })));
      if (n.connectivity === "portal") {
        conns.append(h("p", { class: "warn" }, "This network wants you to sign in on a web page before it gives internet access."));
      }
    } catch (e) { conns.replaceChildren(errorBox(e)); }
  }

  let openJoin = null;
  async function loadWifi(rescan) {
    scanBtn.disabled = true;
    if (rescan) scanBtn.textContent = "Scanning…";
    try {
      const { networks } = await api("GET", `/api/wifi${rescan ? "?rescan=true" : ""}`);
      if (!networks.length) { wifi.replaceChildren(h("p", { class: "empty" }, "No networks in range. Try scanning again.")); return; }
      wifi.replaceChildren(h("ul", { class: "list" }, networks.map((n) => wifiRow(n))));
    } catch (e) {
      wifi.replaceChildren(errorBox(e));
    } finally {
      scanBtn.disabled = false;
      scanBtn.textContent = "Scan again";
    }
  }

  function wifiRow(n) {
    const name = h("span", { class: "name" }, n.ssid);
    if (n.in_use) name.append(h("span", { class: "tag ok" }, "Connected"));
    const meta = h("span", { class: "meta" }, `${SECURITY[n.security] || n.security} · ${band(n.frequency_mhz)} · ${n.strength}%`);
    const li = h("li", { class: "has-join" }, name, h("span", { class: "row" }, meta));
    if (!n.in_use && n.security !== "enterprise") {
      const joinBtn = h("button", { type: "button", class: "ghost small", "aria-expanded": "false" }, "Join");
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
      submit.disabled = true; submit.textContent = "Joining… (up to 30 s)";
      try {
        await api("POST", "/api/wifi/connect", { ssid: n.ssid, passphrase: pass ? pass.value : null });
        toast(`Joined ${n.ssid}.`);
        openJoin = null;
        loadWifi(false); loadConns();
      } catch (e) {
        err.textContent = e.message;
        submit.disabled = false; submit.textContent = "Try again";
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

  async function loadTs() {
    tsBtn.disabled = true;
    try {
      const s = await api("GET", "/api/tailscale");
      const [label, cls] = TS_STATE[s.backend_state] || [s.backend_state || "Unknown", "warn"];
      const parts = [h("p", { class: cls }, label)];
      if (s.auth_url && s.auth_url.startsWith("https://login.tailscale.com/")) {
        parts.push(h("p", {}, h("a", { href: s.auth_url, target: "_blank", rel: "noopener noreferrer" }, "Sign in to Tailscale")));
      }
      const dl = h("dl", { class: "facts" });
      if (s.tailnet) dl.append(h("dt", {}, "Tailnet"), h("dd", {}, s.tailnet));
      if (s.this_device) {
        dl.append(h("dt", {}, "This device"), h("dd", {}, s.this_device.dns_name || s.this_device.hostname));
        if (s.this_device.ips.length) dl.append(h("dt", {}, "Address"), h("dd", {}, s.this_device.ips[0]));
      }
      if (dl.childElementCount) parts.push(dl);
      if (s.peers.length) {
        parts.push(h("h3", {}, `Devices · ${s.peers.filter((p) => p.online).length} online`));
        parts.push(h("ul", { class: "list" }, s.peers.map((p) => h("li", {},
          h("span", { class: "name" }, p.hostname),
          h("span", { class: `meta ${p.online ? "ok" : ""}` }, `${p.os} · ${p.ips[0] || ""} · ${p.online ? "online" : "offline"}`)))));
      }
      ts.replaceChildren(...parts);
    } catch (e) {
      ts.replaceChildren(errorBox(e));
    } finally { tsBtn.disabled = false; }
  }

  scanBtn.addEventListener("click", () => loadWifi(true));
  tsBtn.addEventListener("click", loadTs);
  loadConns(); loadWifi(false); loadTs();
}

// ------------------------------------------------------------------ settings

function renderSettings(main) {
  const vaultBox = h("div", {}, skeleton(2));
  const account = h("div", {}, skeleton(2));
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Settings"))),
    h("div", { class: "grid" },
      h("section", { class: "card", "aria-labelledby": "v-title" },
        h("div", { class: "card-head" }, h("h2", { id: "v-title" }, "Vault")), vaultBox),
      h("section", { class: "card", "aria-labelledby": "a-title" },
        h("div", { class: "card-head" }, h("h2", { id: "a-title" }, "Account")), account))));

  const drawVault = () => {
    const st = vault.state;
    const label = st === "unlocked" ? ["Unlocked", "ok"] : st === "locked" ? ["Locked", "warn"] : ["Not set up", "warn"];
    vaultBox.replaceChildren(
      h("dl", { class: "facts" },
        h("dt", {}, "State"), h("dd", { class: label[1] }, label[0]),
        h("dt", {}, "Locks after"), h("dd", {}, `${vault.idleMinutes} minutes without use`),
        h("dt", {}, "Encryption"), h("dd", {}, "XChaCha20-Poly1305, key from your passphrase (Argon2id)")),
      h("div", { class: "row", style: undefined },
        st === "unlocked" ? h("button", { type: "button", class: "ghost", onclick: lockVault }, "Lock now") :
          h("a", { class: "button ghost", href: "#/notes" }, st === "locked" ? "Unlock" : "Set up")));
    vaultBox.lastChild.style.marginTop = "16px";
  };
  vault.refresh().then(drawVault).catch((e) => vaultBox.replaceChildren(errorBox(e)));
  vault.listeners.add(drawVault);

  api("GET", "/api/me").then((me) => {
    account.replaceChildren(
      h("dl", { class: "facts" }, h("dt", {}, "Signed in as"), h("dd", {}, me.name || me.user || "Unknown")),
      me.logout_url ? h("div", { class: "row" }, h("a", { class: "button ghost", href: me.logout_url }, "Sign out")) : null);
    if (account.lastChild && me.logout_url) account.lastChild.style.marginTop = "16px";
  }).catch((e) => account.replaceChildren(errorBox(e)));

  return () => vault.listeners.delete(drawVault);
}

async function lockVault() {
  try {
    await api("POST", "/api/vault/lock");
    vault.set("locked");
    toast("Vault locked.");
  } catch (e) { toast(e.message); }
}

// ------------------------------------------------------------------ start

document.addEventListener("DOMContentLoaded", () => {
  $("#lock-btn").addEventListener("click", async () => {
    // Save any open note before the key goes away.
    if (cleanup) { try { await cleanup(); } catch { /* ignore */ } cleanup = null; }
    await lockVault();
    navigate();
  });
  api("GET", "/api/me").then((me) => { $("#who").textContent = me.name || me.user || ""; }).catch(() => {});
  vault.refresh().catch(() => {});
  window.addEventListener("hashchange", navigate);
  navigate();
});
