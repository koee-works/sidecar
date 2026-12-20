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

/** A Lucide icon from the bundled sprite (design/icons.json lists what's available). */
function icon(name, cls = "") {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("class", `sc-icon ${cls}`.trim());
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(ns, "use");
  use.setAttribute("href", `/assets/icons.svg#${name}`);
  svg.append(use);
  return svg;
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
  mode: null, // "account" (the sign-in password) | "separate" | null before setup
  hasRecoveryKey: false,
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
    this.mode = v.mode || null;
    this.hasRecoveryKey = !!v.has_recovery_key;
    this.set(v.state);
  },
  /** What the unlock screen calls the secret. */
  secretName() { return this.mode === "account" ? "account password" : "vault passphrase"; },
};

/**
 * Shows a new recovery key once, with ways to keep it. Calls onDone() after the owner
 * confirms they saved it.
 */
function recoveryKeyPanel(key, onDone, doneLabel = "Continue") {
  const copyBtn = h("button", { type: "button", class: "ghost", onclick: async () => {
    try { await navigator.clipboard.writeText(key); copyBtn.textContent = "Copied"; }
    catch { copyBtn.textContent = "Select the key and copy it"; }
  } }, "Copy");
  const download = () => {
    const text = `Sidecar recovery key\n\n${key}\n\nMade ${new Date().toLocaleString()}.\n` +
      "It opens your Sidecar's notes and files if you forget your password or reset the device.\n" +
      "Keep it somewhere safe and away from the Sidecar.\n";
    const url = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
    const a = h("a", { href: url, download: "sidecar-recovery-key.txt" });
    document.body.append(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  const saved = h("input", { type: "checkbox", id: "rk-saved" });
  const cont = h("button", { type: "button", disabled: true, onclick: onDone }, doneLabel);
  saved.addEventListener("change", () => { cont.disabled = !saved.checked; });
  return h("div", { class: "recovery" },
    h("h2", {}, "Save your recovery key"),
    h("p", { class: "muted" }, "If you forget your password or reset the Sidecar, this key is the only way to open your notes and files. Nobody else has a copy."),
    h("p", { class: "recovery-key", "aria-label": "Recovery key" }, key),
    h("div", { class: "row no-print" },
      copyBtn,
      h("button", { type: "button", class: "ghost", onclick: download }, "Download"),
      h("button", { type: "button", class: "ghost", onclick: () => window.print() }, "Print")),
    h("p", { class: "warn-text" }, "Lose both the password and this key, and the data can't be recovered."),
    h("label", { class: "inline no-print", for: "rk-saved" }, saved, "I saved my recovery key somewhere safe"),
    h("div", { class: "row no-print" }, cont));
}

function minLength(input, err, what) {
  if (input.value.length >= 12) return true;
  err.textContent = `Use at least 12 characters for the ${what}.`;
  input.focus();
  return false;
}

/** Renders the setup, unlock or recovery form. Calls onOpen() once the vault is unlocked. */
function vaultGate(onOpen) {
  const card = h("div", { class: "card" });
  const view = h("div", { class: "gate" }, card);
  if (vault.state === "uninitialized") createForm();
  else unlockForm();
  return view;

  function createForm() {
    const err = h("div", { class: "error-text", role: "alert" });
    const pass = h("input", { type: "password", id: "vault-pass", autocomplete: "new-password", required: true });
    const again = h("input", { type: "password", id: "vault-pass2", autocomplete: "new-password", required: true });
    const submit = h("button", { type: "submit" }, "Create vault");
    const form = h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (!minLength(pass, err, "passphrase")) return;
      if (pass.value !== again.value) { err.textContent = "The two passphrases don't match."; again.focus(); return; }
      submit.disabled = true; submit.textContent = "Creating…";
      try {
        const r = await api("POST", "/api/vault/setup", { passphrase: pass.value, mode: "separate" });
        pass.value = again.value = "";
        vault.mode = "separate"; vault.hasRecoveryKey = true;
        card.replaceChildren(recoveryKeyPanel(r.recovery_key, () => { vault.set("unlocked"); onOpen(); }, "Open my notes"));
      } catch (e) {
        err.textContent = e.message;
        submit.disabled = false; submit.textContent = "Create vault";
      }
    } },
      h("div", { class: "field" }, h("label", { for: "vault-pass" }, "Choose a vault passphrase"), pass,
        h("div", { class: "hint" }, "At least 12 characters. It encrypts your notes and files on the Sidecar.")),
      h("div", { class: "field" }, h("label", { for: "vault-pass2" }, "Type it again"), again),
      err, h("div", { class: "row" }, submit));
    card.replaceChildren(
      h("h1", {}, "Set up your vault"),
      h("p", { class: "muted" }, "Notes and other app data are stored encrypted. Pick a passphrase to create the vault. You'll get a recovery key next."),
      form);
    setTimeout(() => pass.focus(), 0);
  }

  function unlockForm() {
    const name = vault.secretName();
    const err = h("div", { class: "error-text", role: "alert" });
    const pass = h("input", { type: "password", id: "vault-pass", autocomplete: "current-password", required: true });
    const submit = h("button", { type: "submit" }, "Unlock");
    const form = h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      submit.disabled = true; submit.textContent = "Unlocking…";
      try {
        await api("POST", "/api/vault/unlock", { passphrase: pass.value });
        pass.value = "";
        vault.set("unlocked");
        onOpen();
      } catch (e) {
        err.textContent = e.status === 403 ? `That ${name} didn't unlock the vault.` : e.message;
        submit.disabled = false; submit.textContent = "Unlock";
        pass.select();
      }
    } },
      h("div", { class: "field" }, h("label", { for: "vault-pass" }, name.charAt(0).toUpperCase() + name.slice(1)), pass,
        vault.mode === "account" ? h("div", { class: "hint" }, "The password you sign in to Sidecar with.") : null),
      err,
      h("div", { class: "row" }, submit,
        vault.hasRecoveryKey ? h("button", { type: "button", class: "link", onclick: recoverForm }, "Forgot it? Use your recovery key") : null));
    card.replaceChildren(
      h("h1", {}, "Vault locked"),
      h("p", { class: "muted" }, `Notes and files are encrypted. Unlock the vault to open them. It locks again after ${vault.idleMinutes} minutes without use.`),
      form);
    setTimeout(() => pass.focus(), 0);
  }

  function recoverForm() {
    const account = vault.mode === "account";
    const what = account ? "password" : "passphrase";
    const err = h("div", { class: "error-text", role: "alert" });
    const key = h("input", { type: "text", id: "rk", autocomplete: "off", autocapitalize: "characters", spellcheck: "false", class: "mono", placeholder: "XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX", required: true });
    const pass = h("input", { type: "password", id: "rk-pass", autocomplete: "new-password", required: true });
    const again = h("input", { type: "password", id: "rk-pass2", autocomplete: "new-password", required: true });
    const submit = h("button", { type: "submit" }, "Open vault");
    const form = h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (key.value.replace(/[\s-]/g, "").length !== 32) { err.textContent = "A recovery key has 32 letters and digits, in 8 groups of 4."; key.focus(); return; }
      if (!minLength(pass, err, what)) return;
      if (pass.value !== again.value) { err.textContent = `The two ${what}s don't match.`; again.focus(); return; }
      submit.disabled = true; submit.textContent = "Opening…";
      try {
        await api("POST", "/api/vault/recover", { recovery_key: key.value, new_passphrase: pass.value });
        key.value = pass.value = again.value = "";
        vault.set("unlocked");
        toast(account ? "Vault opened. It now uses your current password." : "Vault opened with its new passphrase.");
        onOpen();
      } catch (e) {
        err.textContent = e.message;
        submit.disabled = false; submit.textContent = "Open vault";
      }
    } },
      h("div", { class: "field" }, h("label", { for: "rk" }, "Recovery key"), key,
        h("div", { class: "hint" }, "Capitals and dashes are optional.")),
      h("div", { class: "field" }, h("label", { for: "rk-pass" }, account ? "Your current account password" : "New vault passphrase"), pass,
        h("div", { class: "hint" }, account
          ? "The password you sign in with now. From here on it unlocks the vault too."
          : "At least 12 characters. It replaces the old passphrase.")),
      h("div", { class: "field" }, h("label", { for: "rk-pass2" }, "Type it again"), again),
      err,
      h("div", { class: "row" }, submit, h("button", { type: "button", class: "link", onclick: unlockForm }, "Back")));
    card.replaceChildren(
      h("h1", {}, "Use your recovery key"),
      h("p", { class: "muted" }, "Use this if you forgot your " + vault.secretName() + " or the Sidecar was reset. Your recovery key stays the same."),
      form);
    setTimeout(() => key.focus(), 0);
  }
}

// ------------------------------------------------------------------ router

const routes = { home: renderHome, notes: renderNotes, files: renderFiles, network: renderNetwork, settings: renderSettings };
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

// ------------------------------------------------------------------ theme

/** Display theme: palette (from /assets/themes.json), light/dark/system mode and density. */
const theme = {
  prefs: { palette: "sidecar", mode: "system", density: "standard" },
  apply(p) {
    this.prefs = p;
    const root = document.documentElement;
    if (p.palette && p.palette !== "sidecar") root.dataset.palette = p.palette; else delete root.dataset.palette;
    if (p.mode === "light" || p.mode === "dark") root.dataset.theme = p.mode; else delete root.dataset.theme;
    if (p.density === "dense" || p.density === "comfy") root.dataset.density = p.density; else delete root.dataset.density;
    try { localStorage.setItem("sidecar.theme", JSON.stringify(p)); } catch { /* ignore */ }
  },
  async load() { this.apply(await api("GET", "/api/prefs")); },
  async save(p) {
    const before = this.prefs;
    this.apply(p); // feel instant; roll back if the Sidecar refuses
    try { this.apply(await api("PUT", "/api/prefs", p)); } catch (e) { this.apply(before); throw e; }
  },
};

// ------------------------------------------------------------------ home

const TS_STATE = {
  Running: ["Connected", "ok"], NeedsLogin: ["Needs sign-in", "warn"],
  NeedsMachineAuth: ["Waiting for approval", "warn"], Stopped: ["Stopped", "warn"],
  Starting: ["Starting", "warn"], NoState: ["Not set up", "bad"],
};
const KIND = { wifi: "Wi-Fi", ethernet: "Ethernet", usb_host: "Computer (USB)", vpn: "VPN", other: "Other" };

function statusTile(label, iconName) {
  const value = h("div", { class: "value muted" }, "…");
  return { el: h("div", { class: "status" }, h("div", { class: "label" }, icon(iconName), label), value), value };
}
function setStatus(t, text, cls) { t.value.textContent = text; t.value.className = `value ${cls || ""}`; }

// Section pages: full-width sections, one per row (see .sections in app.css).
function sections(...cards) { return h("div", { class: "sections" }, cards); }
// A section's own parts side by side; wraps to one column when narrow.
function subgrid(...parts) { return h("div", { class: "subgrid" }, parts.map((p) => h("div", {}, p))); }
// A part of a section that opens to show more. Remembers being open across
// refreshes, which redraw the section.
const openFolds = new Set();
function fold(key, title, ...content) {
  const d = h("details", { class: "fold", open: openFolds.has(key) }, h("summary", {}, icon("chevron-right"), title), content);
  d.addEventListener("toggle", () => { if (d.open) openFolds.add(key); else openFolds.delete(key); });
  return d;
}

function renderHome(main) {
  const internet = statusTile("Internet", "globe");
  const tailscale = statusTile("Home network (Tailscale)", "house");
  const vaultTile = statusTile("Vault", "lock");
  const asleep = sleepBanner();
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Home"), h("p", { class: "muted" }, "Your Sidecar at a glance."))),
    asleep,
    h("div", { class: "status-strip" }, internet.el, tailscale.el, vaultTile.el),
    h("h3", {}, "Apps"),
    h("div", { class: "tiles" },
      h("a", { class: "tile", href: "#/notes" }, icon("notebook-pen", "sc-icon--lg"), h("strong", {}, "Notes"), h("span", {}, "Encrypted markdown notes")),
      h("a", { class: "tile", href: "#/files" }, icon("folder", "sc-icon--lg"), h("strong", {}, "Files"), h("span", {}, "Encrypted files, and this computer's")),
      h("a", { class: "tile", href: "#/network" }, icon("network", "sc-icon--lg"), h("strong", {}, "Network"), h("span", {}, "Wi-Fi, USB link and Tailscale")),
      h("a", { class: "tile", href: "#/settings" }, icon("settings", "sc-icon--lg"), h("strong", {}, "Settings"), h("span", {}, "Vault, account and power")))));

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
  const newBtn = h("button", { type: "button", class: "small" }, icon("plus"), "New note");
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
const UPLINK = { ethernet: "Ethernet", known_wifi: "Wi-Fi", host_shared: "Shared by this computer", phone_hotspot: "Phone hotspot" };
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
  const undo = h("button", { type: "button", class: "ghost small" }, "Undo");
  const el = h("div", { class: "change-panel", role: "status", "aria-live": "polite" },
    h("div", {}, msg, count), undo);
  document.body.append(el);
  return {
    count, undo,
    set(text, cls) { msg.textContent = text; msg.className = `change-msg ${cls || ""}`; count.textContent = ""; },
    close(ms) { setTimeout(() => el.remove(), ms); },
  };
}

function renderNetwork(main) {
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
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Network"),
      h("p", { class: "muted" }, "How the Sidecar reaches the internet and your home network."))),
    sections(
      h("section", { class: "card", "aria-labelledby": "c-title" },
        h("div", { class: "card-head" }, h("h2", { id: "c-title" }, icon("network"), "Connections"), reconnectBtn), conns),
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
        h("p", {}, h("strong", {}, "Sign-in page open. "),
          `Finish signing in to ${p.network || "the network"} in the other tab. The Sidecar notices within a few seconds. The page closes in ${mins} min.`),
        vpnNote, fallback,
        h("span", { class: "row" },
          h("button", { type: "button", class: "small", onclick: open }, icon("external-link"), "Open sign-in page again"),
          h("button", { type: "button", class: "ghost small", onclick: stop }, "Stop")));
    }
    return h("div", { class: "banner portal-banner", role: "status" },
      h("p", {}, h("strong", {}, `${name} wants you to sign in. `),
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
        parts.push(h("p", { class: "banner" },
          `${n.pending_change.description} is waiting for confirmation. It undoes itself in ${n.pending_change.rollback_in_secs} s.`,
          h("span", { class: "row" }, h("button", { type: "button", class: "ghost small", onclick: async () => {
            try { await api("POST", "/api/net/rollback", { id: n.pending_change.id }); toast("Undone."); } catch (e) { toast(e.message); }
            refreshAll();
          } }, "Undo now"))));
      }
      const ks = n.kill_switch;
      if (ks && ks.blocking) {
        parts.push(h("div", { class: "banner bad-banner", role: "alert" },
          h("strong", {}, "No internet: the kill switch is on."),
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
        parts.push(h("p", { class: "warn" }, "No internet yet. Join a Wi-Fi network below, plug in Ethernet, or turn on internet sharing on this computer."));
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

      const ways = Array.isArray(n.uplinks) && n.uplinks.length ? [h("h3", {}, "Ways to the internet"),
        h("ul", { class: "list" }, n.uplinks.map((u) => {
          const name = h("span", { class: "name" }, UPLINK[u.kind] || u.kind, u.name ? h("span", { class: "meta" }, `  ${u.name}`) : null);
          if (u.active) name.append(h("span", { class: "tag ok" }, "In use"));
          const state = !u.healthy ? ["No internet", "warn"] : u.connectivity === "portal" ? ["Sign-in page", "warn"] : ["Working", "ok"];
          return h("li", {}, name, h("span", { class: `meta ${state[1]}` }, state[0]));
        }))] : null;
      const safety = n.settings ? settingsToggles(n.settings, ks) : null;
      if (ways || safety) parts.push(subgrid(ways, safety));

      parts.push(fold("net-interfaces", `Interfaces · ${n.interfaces.length}`,
        n.interfaces.length ? h("ul", { class: "list" }, n.interfaces.map((i) => {
          const up = i.state === "connected";
          const name = h("span", { class: "name" }, KIND[i.kind] || i.kind, h("span", { class: "meta" }, `  ${i.name}`));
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
    const toggle = (key, id, label, hint, checked) => {
      const box = h("input", { type: "checkbox", id, checked: checked ? true : null });
      box.addEventListener("change", async () => {
        const want = box.checked;
        box.disabled = true;
        try { await runChange(() => api("POST", "/api/net/settings", { [key]: want })); }
        catch (e) { box.checked = !want; if (e.message !== "Undone.") toast(e.message); }
        box.disabled = false;
        refreshAll();
      });
      return h("div", { class: "toggle" },
        h("label", { class: "inline", for: id }, box, h("span", {}, label, h("span", { class: "hint" }, hint))));
    };
    const armed = ks && Array.isArray(ks.armed_for) && ks.armed_for.length && !ks.blocking
      ? ` Watching ${ks.armed_for.join(", ")} now.` : "";
    return [
      h("h3", {}, "Access and safety"),
      toggle("dashboard_on_networks", "set-dash", "Also open the dashboard on Wi-Fi and other networks",
        st.dashboard_on_networks
          ? "On: anyone on the same network can reach your sign-in page. Turn off on public Wi-Fi."
          : "Off: only this computer (over USB) and your Tailscale devices can reach it.",
        st.dashboard_on_networks),
      toggle("kill_switch", "set-ks", "Block internet if a full-tunnel VPN drops",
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
      h("dt", {}, "USB link"), h("dd", { class: cls }, text),
      usb.dashboard_address ? h("dt", {}, "Dashboard") : null,
      usb.dashboard_address ? h("dd", {}, usb.dashboard_address) : null);
  }

  // ---- VPN profiles (only shown when the helper reports them)
  function renderVpn(list) {
    vpnCard.hidden = false;
    const rows = list.map((v) => {
      const kindLabel = { wireguard: "WireGuard", openvpn: "OpenVPN", netbird: "NetBird", tailscale: "Tailscale", zerotier: "ZeroTier" }[v.kind] || v.kind;
      const name = h("span", { class: "name" }, v.name, h("span", { class: "meta" }, `  ${kindLabel}`));
      if (v.detail) name.append(h("div", { class: "meta detail" }, v.detail));
      if (v.active) name.append(h("span", { class: "tag ok" }, v.full_tunnel ? "On · all traffic" : "On"));
      const toggle = h("button", { type: "button", class: "ghost small" },
        v.kind === "zerotier" ? "Leave" : v.active ? "Turn off" : "Turn on");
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
        const setup = h("button", { type: "button", class: "ghost small" }, "Sign in");
        setup.addEventListener("click", () => netbirdSignIn(setup));
        actions.prepend(setup);
      }
      if (v.kind === "wireguard" || v.kind === "openvpn") {
        const del = h("button", { type: "button", class: "danger small" }, "Remove");
        del.addEventListener("click", async () => {
          if (del.dataset.armed !== "1") {
            del.dataset.armed = "1"; del.textContent = `Remove “${v.name}”?`;
            setTimeout(() => { del.dataset.armed = ""; del.textContent = "Remove"; }, 4000);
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
    const details = fold("zerotier-join", "Join a ZeroTier network");
    const id = h("input", { type: "text", id: "zt-id", maxlength: "16", autocomplete: "off", spellcheck: "false", class: "mono" });
    const allowDefault = h("input", { type: "checkbox", id: "zt-default" });
    const err = h("div", { class: "error-text", role: "alert" });
    const go = h("button", { type: "submit", class: "small" }, "Join");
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
    const go = h("button", { type: "submit", class: "small" }, "Connect NetBird");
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
    const details = fold("vpn-add", "Add a VPN profile");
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
    const save = h("button", { type: "submit", class: "small" }, "Add profile");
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
      const { networks } = await api("GET", `/api/wifi${rescan ? "?rescan=true" : ""}`);
      openJoin = null;
      if (!networks.length) { wifi.replaceChildren(h("p", { class: "empty" }, "No networks in range. Try scanning again.")); return; }
      wifi.replaceChildren(h("ul", { class: "list" }, networks.map((n) => wifiRow(n))));
    } catch (e) {
      wifi.replaceChildren(errorBox(e));
    } finally {
      scanBtn.disabled = false;
      scanBtn.replaceChildren(icon("refresh-cw"), "Scan again");
      scanBtn.removeAttribute("aria-busy");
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
      const parts = [h("p", { class: cls }, label)];
      // A sign-in link from the status, or from the last "connect" or server switch.
      const authUrl = s.auth_url || (s.backend_state === "NeedsLogin" ? lastAuthUrl : null);
      if (authUrl && /^https:\/\//.test(authUrl)) {
        parts.push(h("p", {}, h("a", { href: authUrl, target: "_blank", rel: "noopener noreferrer" }, "Sign in to finish connecting")));
      }
      const dl = h("dl", { class: "facts" });
      if (s.tailnet) dl.append(h("dt", {}, "Tailnet"), h("dd", {}, s.tailnet));
      if (s.this_device) {
        dl.append(h("dt", {}, "This device"), h("dd", {}, s.this_device.dns_name || s.this_device.hostname));
        if (s.this_device.ips.length) dl.append(h("dt", {}, "Address"), h("dd", {}, s.this_device.ips[0]));
      }
      if (dl.childElementCount) parts.push(dl);
      parts.push(tailscaleActions(s));
      const devices = s.peers.length ? [h("h3", {}, `Devices · ${s.peers.filter((p) => p.online).length} online`),
        h("ul", { class: "list" }, s.peers.map((p) => h("li", {},
          h("span", { class: "name" }, p.hostname),
          h("span", { class: `meta ${p.online ? "ok" : ""}` }, `${p.os} · ${p.ips[0] || ""} · ${p.online ? "online" : "offline"}`))))] : null;
      ts.replaceChildren(devices ? subgrid(parts, devices) : h("div", {}, parts));
    } catch (e) {
      ts.replaceChildren(errorBox(e));
    } finally { tsBtn.disabled = false; }
  }

  function tailscaleActions(s) {
    const running = s.backend_state === "Running";
    const btn = h("button", { type: "button", class: "ghost small" }, running ? "Disconnect" : "Connect");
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
    row.style.margin = "12px 0 4px";
    return h("div", {}, row, headscaleForm());
  }

  // Tailscale's client can sign in to a self-hosted Headscale server instead.
  function headscaleForm() {
    const details = fold("ts-headscale", "Use your own server (Headscale)");
    const server = h("input", { type: "text", id: "hs-url", placeholder: "https://headscale.example.com", autocomplete: "off", spellcheck: "false" });
    const key = h("input", { type: "password", id: "hs-key", autocomplete: "off" });
    const err = h("div", { class: "error-text", role: "alert" });
    const go = h("button", { type: "submit", class: "small" }, "Switch server");
    const back = h("button", { type: "button", class: "ghost small" }, "Back to Tailscale's servers");
    async function switchTo(loginServer, authKey, button) {
      // Switching signs out of the current server; ask once by arming the button.
      if (button.dataset.armed !== "1") {
        button.dataset.armed = "1";
        const label = button.textContent;
        button.textContent = "This signs out of the current server. Click again";
        setTimeout(() => { button.dataset.armed = ""; button.textContent = label; }, 5000);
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

// ------------------------------------------------------------------ settings

function appearanceCard() {
  const box = h("div", {}, skeleton(2));
  const card = h("section", { class: "card appearance", "aria-labelledby": "ap-title" },
    h("div", { class: "card-head" }, h("h2", { id: "ap-title" }, icon("sun"), "Appearance")), box);
  const err = h("p", { class: "error", role: "alert" });

  async function pick(p) {
    err.textContent = "";
    try { await theme.save(p); draw(); } catch (e) { err.textContent = e.message; draw(); }
  }

  let themes = [];
  function draw() {
    const cur = theme.prefs;
    const dark = cur.mode === "dark" || (cur.mode === "system" && matchMedia("(prefers-color-scheme: dark)").matches);
    const modes = [["system", "Match computer", "monitor-smartphone"], ["light", "Light", "sun"], ["dark", "Dark", "moon"]];
    const densities = [["dense", "Dense"], ["standard", "Standard"], ["comfy", "Comfy"]];
    box.replaceChildren(subgrid([
      h("div", { class: "field" }, h("div", { class: "label", id: "mode-label" }, "Mode"),
        h("div", { class: "segmented", role: "group", "aria-labelledby": "mode-label" },
          modes.map(([id, label, ic]) => h("button", {
            type: "button", "aria-pressed": String(cur.mode === id),
            onclick: () => pick({ ...cur, mode: id }),
          }, icon(ic), label)))),
      h("div", { class: "field" }, h("div", { class: "label", id: "density-label" }, "Density"),
        h("div", { class: "segmented", role: "group", "aria-labelledby": "density-label" },
          densities.map(([id, label]) => h("button", {
            type: "button", "aria-pressed": String((cur.density || "standard") === id),
            onclick: () => pick({ ...cur, density: id }),
          }, label))),
        h("div", { class: "hint" }, "How much fits on screen: smaller controls and text, or more room to tap."))],
      h("div", { class: "field" }, h("div", { class: "label", id: "theme-label" }, "Theme"),
        h("div", { class: "theme-grid", role: "radiogroup", "aria-labelledby": "theme-label" },
          themes.map((t) => {
            const sw = h("span", { class: "theme-swatch", "aria-hidden": "true" },
              (dark ? t.swatches.dark : t.swatches.light).map((c) => { const s = h("span"); s.style.background = c; return s; }));
            return h("button", {
              type: "button", class: "theme-option", role: "radio", "aria-checked": String(cur.palette === t.id),
              onclick: () => pick({ ...cur, palette: t.id }),
            }, sw, h("span", { class: "theme-name" }, t.label), cur.palette === t.id ? icon("check") : null);
          })))),
      err);
  }

  Promise.all([fetch("/assets/themes.json", { credentials: "same-origin" }).then((r) => r.json()), theme.load()])
    .then(([list]) => { themes = list; draw(); })
    .catch((e) => box.replaceChildren(errorBox(e)));
  return card;
}

function renderSettings(main) {
  const pCard = powerCard();
  const rCard = rescueCard();
  const vaultBox = h("div", {}, skeleton(2));
  const account = h("div", {}, skeleton(2));
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Settings"))),
    sections(
      h("section", { class: "card", "aria-labelledby": "v-title" },
        h("div", { class: "card-head" }, h("h2", { id: "v-title" }, "Vault")), vaultBox),
      h("section", { class: "card", "aria-labelledby": "a-title" },
        h("div", { class: "card-head" }, h("h2", { id: "a-title" }, "Account")), account),
      appearanceCard(), pCard, rCard)));

  const drawVault = () => {
    const st = vault.state;
    const label = st === "unlocked" ? ["Unlocked", "ok"] : st === "locked" ? ["Locked", "warn"] : ["Not set up", "warn"];
    vaultBox.replaceChildren(
      h("dl", { class: "facts" },
        h("dt", {}, "State"), h("dd", { class: label[1] }, label[0]),
        h("dt", {}, "Locks after"), h("dd", {}, `${vault.idleMinutes} minutes without use`),
        st === "uninitialized" ? null : [
          h("dt", {}, "Unlocks with"), h("dd", {}, vault.mode === "account" ? "Your account password" : "A separate vault passphrase"),
          h("dt", {}, "Recovery key"), h("dd", { class: vault.hasRecoveryKey ? "ok" : "warn" }, vault.hasRecoveryKey ? "Made" : "None yet")]),
      h("div", { class: "row vault-actions" },
        st === "unlocked" ? h("button", { type: "button", class: "ghost", onclick: lockVault }, "Lock now") :
          h("a", { class: "button ghost", href: "#/notes" }, st === "locked" ? "Unlock" : "Set up"),
        st === "unlocked" ? newKeyButton() : null),
      fold("vault-crypto", "How your notes are protected",
        h("dl", { class: "facts" },
          h("dt", {}, "Encryption"), h("dd", {}, "XChaCha20-Poly1305"),
          h("dt", {}, "Key"), h("dd", {}, "Made from your password or passphrase with Argon2id. Kept only in memory while unlocked."))));
  };
  // Two clicks, because the old key stops working.
  const newKeyButton = () => {
    let armed = false;
    const b = h("button", { type: "button", class: "ghost", onclick: async () => {
      if (!armed) {
        armed = true;
        b.textContent = vault.hasRecoveryKey ? "Old key stops working. Click again" : "Click again to make it";
        return;
      }
      b.disabled = true;
      try {
        const r = await api("POST", "/api/vault/recovery-key");
        vault.hasRecoveryKey = true;
        vaultBox.replaceChildren(recoveryKeyPanel(r.recovery_key, drawVault, "Done"));
      } catch (e) { toast(e.message); b.disabled = false; }
    } }, vault.hasRecoveryKey ? "Make a new recovery key" : "Make a recovery key");
    return b;
  };
  vault.refresh().then(drawVault).catch((e) => vaultBox.replaceChildren(errorBox(e)));
  vault.listeners.add(drawVault);

  api("GET", "/api/me").then((me) => {
    account.replaceChildren(
      h("dl", { class: "facts" }, h("dt", {}, "Signed in as"), h("dd", {}, me.name || me.user || "Unknown")),
      ...(me.logout_url ? [h("div", { class: "row" }, h("a", { class: "button ghost", href: me.logout_url }, "Sign out"))] : []));
    if (account.lastChild && me.logout_url) account.lastChild.style.marginTop = "16px";
  }).catch((e) => account.replaceChildren(errorBox(e)));

  return () => { vault.listeners.delete(drawVault); pCard.dispose(); rCard.dispose(); };
}

async function lockVault() {
  try {
    await api("POST", "/api/vault/lock");
    vault.set("locked");
    toast("Vault locked.");
  } catch (e) { toast(e.message); }
}

// ------------------------------------------------------------------ phone rescue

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
function rescueCard() {
  const body = h("div", {}, skeleton(3));
  let timer = null;
  let showPassword = false;

  const toggle = (id, label, hint, checked, onchange) => {
    const box = h("input", { type: "checkbox", id, checked: checked ? true : null });
    box.addEventListener("change", async () => {
      box.disabled = true;
      try { draw(await onchange(box.checked)); } catch (e) { box.checked = !box.checked; toast(e.message); }
      box.disabled = false;
    });
    return h("div", { class: "toggle" }, h("label", { class: "inline", for: id }, box, h("span", {}, label, h("span", { class: "hint" }, hint))));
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
      return [h("h3", {}, icon("bluetooth"), " Bluetooth remote"),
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
      phones.append(h("li", {}, h("div", { class: "name" }, icon("smartphone"), " ", d.name || d.address, " ", ...tags),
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
          busyButton("Stop pairing", null, "ghost", async () => draw(await api("POST", "/api/rescue/pairing", { open: false })))));
    } else {
      pairing = h("div", { class: "row" },
        busyButton("Pair a phone", "bluetooth", "", async () => draw(await api("POST", "/api/rescue/pairing", { open: true }))),
        h("a", { class: "button ghost", href: REMOTE_URL, target: "_blank", rel: "noopener" }, icon("external-link"), "Remote page"));
    }
    return [
      h("h3", {}, icon("bluetooth"), " Bluetooth remote"),
      toggle("rescue-bt", "Let paired phones fix the network over Bluetooth",
        "Refresh or undo network changes, join Wi-Fi, use the phone's internet, sleep, restart. Phones can't see your notes or files.",
        bt.enabled, (on) => api("PUT", "/api/rescue/settings", { bluetooth: on })),
      phones, pairing];
  }

  function hotspotPart(hs) {
    const pw = h("code", {}, showPassword ? hs.password : "••••••••••••");
    return [
      h("h3", {}, icon("radio-tower"), " Rescue hotspot"),
      h("p", { class: "muted" }, `A Wi-Fi network the Sidecar makes itself. Join it from any phone and open ${hs.url} for the same controls.`),
      h("dl", { class: "facts" },
        h("dt", {}, "State"), h("dd", { class: hs.active ? "ok" : "" }, hs.active ? "On" : "Off"),
        h("dt", {}, "Network"), h("dd", {}, hs.ssid),
        h("dt", {}, "Password"), h("dd", {}, pw, " ",
          h("button", { type: "button", class: "ghost small", onclick: () => { showPassword = !showPassword; pw.textContent = showPassword ? hs.password : "••••••••••••"; } }, showPassword ? "Hide" : "Show"))),
      toggle("rescue-auto", "Start it by itself after 2 minutes without internet",
        "It stops again once internet is back, or after 10 minutes nobody uses it. While it's on, Wi-Fi can't be used for internet.",
        hs.auto_start, (on) => api("PUT", "/api/rescue/settings", { auto_hotspot: on })),
      h("div", { class: "row" }, busyButton(hs.active ? "Turn off" : "Turn on now", "radio-tower", hs.active ? "ghost" : "", async () => {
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

// ------------------------------------------------------------------ power

/**
 * Shut down, restart, sleep and wake. Each asks first, in place, naming what happens. The
 * vault locks before any of them except wake (the server does it too).
 */
const POWER = {
  sleep: {
    label: "Sleep", icon: "moon", busy: "Going to sleep…",
    ask: "Put the Sidecar to sleep?",
    detail: "Your vault locks, the processor slows down, and Wi-Fi turns off unless it's your internet connection. The USB link and Bluetooth stay on, so you can wake it here or from your phone.",
  },
  restart: {
    label: "Restart", icon: "rotate-ccw", busy: "Restarting…",
    ask: "Restart the Sidecar?",
    detail: "Your vault locks and the dashboard goes away for about a minute. This page comes back by itself.",
  },
  shutdown: {
    label: "Shut down", icon: "power", busy: "Shutting down…", danger: true,
    ask: "Shut down the Sidecar?",
    detail: "Your vault locks and the Sidecar switches off. To turn it back on, unplug it and plug it in again.",
  },
};

const power = {
  sleeping: false,
  /** "shutdown" or "restart" once one has been sent, so the disconnected screen says so. */
  expecting: null,
  listeners: new Set(),
  set(sleeping) {
    if (sleeping === this.sleeping) return;
    this.sleeping = sleeping;
    for (const fn of this.listeners) fn(sleeping);
  },
  async refresh() { this.set(!!(await api("GET", "/api/power")).sleeping); },
  async run(action) {
    if (action !== "wake" && cleanup) { try { await cleanup(); } catch { /* ignore */ } cleanup = null; }
    await api("POST", `/api/power/${action}`);
    if (action === "shutdown" || action === "restart") {
      this.expecting = action;
      vault.set("locked");
      showPoweringDown(action);
      return;
    }
    if (action === "sleep") vault.set("locked");
    this.set(action === "sleep");
    toast(action === "sleep" ? "The Sidecar is asleep." : "The Sidecar is awake.");
  },
};

/** A button that opens an inline "are you sure" panel naming the action. */
function powerControl(action, slot) {
  const p = POWER[action];
  return h("button", { type: "button", class: p.danger ? "danger" : "ghost", onclick: () => {
    const go = h("button", { type: "button", class: p.danger ? "danger" : "", onclick: async () => {
      go.disabled = true; cancel.disabled = true;
      go.setAttribute("aria-busy", "true");
      go.textContent = p.busy;
      try { await power.run(action); slot.replaceChildren(); } catch (e) {
        slot.replaceChildren(errorBox(e));
      }
    } }, p.label);
    const cancel = h("button", { type: "button", class: "ghost", onclick: () => slot.replaceChildren() }, "Cancel");
    slot.replaceChildren(h("div", { class: "confirm", role: "group", "aria-label": p.ask },
      h("strong", {}, p.ask), h("p", { class: "muted" }, p.detail), h("div", { class: "row" }, go, cancel)));
    cancel.focus();
  } }, icon(p.icon), p.label);
}

function wakeButton() {
  return h("button", { type: "button", onclick: async (ev) => {
    const b = ev.currentTarget;
    b.disabled = true; b.setAttribute("aria-busy", "true");
    try { await power.run("wake"); } catch (e) { toast(e.message); b.disabled = false; b.removeAttribute("aria-busy"); }
  } }, icon("sun"), "Wake up");
}

function powerCard() {
  const body = h("div", {}, skeleton(2));
  const draw = () => {
    const slot = h("div", {});
    body.replaceChildren(
      h("dl", { class: "facts" },
        h("dt", {}, "State"), h("dd", { class: power.sleeping ? "warn" : "ok" }, power.sleeping ? "Asleep" : "Awake")),
      h("div", { class: "row power-row" },
        power.sleeping ? wakeButton() : powerControl("sleep", slot),
        powerControl("restart", slot), powerControl("shutdown", slot)),
      slot);
  };
  power.refresh().then(draw).catch((e) => body.replaceChildren(errorBox(e)));
  power.listeners.add(draw);
  const card = h("section", { class: "card", "aria-labelledby": "p-title" },
    h("div", { class: "card-head" }, h("h2", { id: "p-title" }, "Power")), body);
  card.dispose = () => power.listeners.delete(draw);
  return card;
}

/** Shown on Home while asleep. */
function sleepBanner() {
  const el = h("div", { class: "banner sleep-banner", role: "status", hidden: true });
  const draw = () => {
    el.hidden = !power.sleeping;
    el.replaceChildren(h("strong", {}, "The Sidecar is asleep."),
      h("span", { class: "muted" }, " Wi-Fi may be off and the vault is locked."), h("div", { class: "row" }, wakeButton()));
  };
  power.refresh().then(draw).catch(() => {});
  power.listeners.add(draw);
  el.dispose = () => power.listeners.delete(draw);
  return el;
}

function showPoweringDown(action) {
  const restart = action === "restart";
  $("#main").replaceChildren(h("div", { class: "gate" }, h("div", { class: "card", role: "status" },
    h("h1", {}, restart ? "Restarting the Sidecar" : "Shutting down the Sidecar"),
    h("p", { class: "muted" }, restart
      ? "This page reconnects by itself once it's back, usually within a minute."
      : "Wait until the green light stops flashing, then it's safe to unplug. To turn it back on, plug it in again."))));
  $("#lock-btn").hidden = true;
}

// ------------------------------------------------------------------ unplugged

// When the Sidecar stops answering for 5 s (unplugged, or out of range), hide everything on
// the page: on a borrowed computer the tab may stay open after the owner walks away. When it
// answers again, reload, which lands on sign-in if the session ended meanwhile.
const GONE_AFTER_MS = 5000;
let lastAlive = Date.now();
let gone = false;

function hideEverything() {
  gone = true;
  if (cleanup) { try { cleanup(); } catch { /* the server is gone anyway */ } cleanup = null; }
  vault.listeners.clear();
  for (const el of document.querySelectorAll("textarea, input")) el.value = "";
  if (power.expecting) {
    showPoweringDown(power.expecting);
    $("#who").textContent = "";
    statusBar.disconnected(power.expecting === "restart" ? "Sidecar restarting" : "Sidecar off");
    return;
  }
  $("#main").replaceChildren(h("div", { class: "gate" }, h("div", { class: "card", role: "alert" },
    h("h1", {}, "Sidecar disconnected"),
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

function startHeartbeat() {
  setInterval(heartbeat, 1500);
  // Background tabs get slow timers; check as soon as the tab is shown again.
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) heartbeat();
  });
}

// ------------------------------------------------------------------ status bar

/**
 * The strip along the bottom of the window: internet, live speed, Tailscale, VPN, vault and
 * whether the Sidecar itself is answering. Cheap on the Pi: byte counters every 2 s (a read
 * of /proc/net/dev), everything else every 15 s, nothing while the tab is hidden.
 */
const statusBar = (() => {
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
      document.addEventListener("visibilitychange", () => { if (!document.hidden && !gone) { network(); tailscale(); } });
    },
    refresh() { network(); tailscale(); },
    disconnected(label = "Sidecar not responding") {
      for (const t of timers) clearInterval(t);
      timers = [];
      for (const id of ["net", "ts", "vpn", "vault"]) set(id, "–", "");
      for (const id of ["down", "up"]) { const el = $(`#sb-${id} .sb-text`); if (el) el.textContent = "–"; }
      set("link", label, "bad");
    },
  };
})();

// ------------------------------------------------------------------ files
//
// Two panes side by side, each showing one place:
// - "Sidecar": the owner's files, encrypted in the vault (/api/files).
// - "Transfer area": the plain, flat folder the /host/ page and LocalSend use (/api/host/files).
// - "This computer": a folder on the host, reached only through the browser. Where the
//   browser has folder access (Chrome, Edge), the pane can browse and save into the folder
//   the owner picks, after the browser asks them. Elsewhere it shows files they pick, and
//   files copied to it are downloaded. Nothing is installed on the host either way.
// Copy sends the selection to the folder open in the other pane.

const FILE_TYPES = {
  // Only these open in the browser; everything else downloads. Mirrors inline_type() on
  // the server, so a file can never run as a page on Sidecar's address.
  pdf: "application/pdf", png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif",
  webp: "image/webp", webm: "video/webm", mp4: "video/mp4",
  txt: "text/plain", md: "text/plain", markdown: "text/plain", log: "text/plain", csv: "text/plain",
};
function fileExt(name) { const i = name.lastIndexOf("."); return i > 0 ? name.slice(i + 1).toLowerCase() : ""; }
function viewable(name) { return FILE_TYPES[fileExt(name)] || null; }
function fileIcon(e) {
  if (e.kind === "folder") return "folder";
  const t = viewable(e.name) || "";
  return t.startsWith("image/") ? "file-image" : t.startsWith("video/") ? "file-video" : t.startsWith("text/") || t === "application/pdf" ? "file-text" : "file";
}
function fmtSize(n) {
  if (n === null || n === undefined) return "";
  if (n < 1000) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n, i = -1;
  do { v /= 1000; i++; } while (v >= 1000 && i < units.length - 1);
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}
function fmtDate(ms) {
  if (!ms) return "";
  const d = new Date(ms);
  const sameYear = d.getFullYear() === new Date().getFullYear();
  return d.toLocaleDateString(undefined, sameYear ? { month: "short", day: "numeric" } : { year: "numeric", month: "short", day: "numeric" }) +
    (Date.now() - ms < 86400000 ? ` ${d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}` : "");
}

/** Starts a download of a same-origin URL without leaving the page. */
function downloadUrl(url) {
  const a = h("a", { href: url, download: "", hidden: true });
  document.body.append(a);
  a.click();
  a.remove();
}

/** PUT a file with upload progress (fetch can't report it). */
function putFile(url, file, onProgress, signal) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", url);
    xhr.upload.onprogress = (e) => { if (e.lengthComputable && onProgress) onProgress(e.loaded / e.total); };
    xhr.onload = () => {
      let data = null;
      try { data = JSON.parse(xhr.responseText); } catch { /* not JSON */ }
      if (xhr.status >= 200 && xhr.status < 300) return resolve(data);
      if (data && data.code === "vault_locked") vault.set("locked");
      reject(new ApiError((data && data.error) || `The upload failed (${xhr.status}).`, xhr.status, data));
    };
    xhr.onerror = () => reject(new ApiError("The connection to Sidecar dropped.", 0));
    xhr.onabort = () => reject(new ApiError("Stopped.", 0, { code: "aborted" }));
    if (signal) signal.addEventListener("abort", () => xhr.abort(), { once: true });
    xhr.send(file);
  });
}

// ---- remembered host folder (IndexedDB holds the handle; the browser asks again on use)

const hostMemory = {
  db() {
    return new Promise((resolve, reject) => {
      const r = indexedDB.open("sidecar-files", 1);
      r.onupgradeneeded = () => r.result.createObjectStore("handles");
      r.onsuccess = () => resolve(r.result);
      r.onerror = () => reject(r.error);
    });
  },
  async get() {
    try {
      const db = await this.db();
      return await new Promise((resolve) => {
        const q = db.transaction("handles").objectStore("handles").get("host");
        q.onsuccess = () => resolve(q.result || null);
        q.onerror = () => resolve(null);
      });
    } catch { return null; }
  },
  async set(handle) {
    try {
      const db = await this.db();
      db.transaction("handles", "readwrite").objectStore("handles").put(handle, "host");
    } catch { /* private window: just don't remember */ }
  },
};

// ---- places: each one lists, and some can write. Folder refs are opaque to the pane.

const hasFolderAccess = typeof window.showDirectoryPicker === "function";

function vaultPlace() {
  return {
    id: "vault", label: "Sidecar", icon: "hard-drive", canMkdir: true, canRename: true, canUpload: true, canMove: true,
    root: null,
    async list(folder) {
      const r = await api("GET", `/api/files${folder ? `?folder=${encodeURIComponent(folder)}` : ""}`);
      return {
        path: r.path.map((e) => ({ ref: e.id, name: e.name })),
        entries: r.entries.map((e) => ({ ref: e.id, key: e.id, name: e.name, kind: e.kind, size: e.kind === "file" ? e.size : null, modified: e.modified })),
        footer: `${fmtSize(r.used_bytes)} used${r.free_bytes !== null && r.free_bytes !== undefined ? ` · ${fmtSize(r.free_bytes)} free` : ""} · encrypted`,
      };
    },
    url(e, inline) { return `/api/files/${encodeURIComponent(e.ref)}/content${inline ? "?inline=1" : ""}`; },
    async mkdir(folder, name, renameIfTaken) {
      const e = await api("POST", "/api/files/folders", { parent: folder, name, rename_if_taken: !!renameIfTaken });
      return e.id;
    },
    async rename(e, name) { await api("PATCH", `/api/files/${encodeURIComponent(e.ref)}`, { name }); },
    async move(e, folder) { await api("PATCH", `/api/files/${encodeURIComponent(e.ref)}`, { parent: folder }); },
    async remove(e) { await api("DELETE", `/api/files/${encodeURIComponent(e.ref)}`); },
    upload(folder, name, file, onProgress, signal) {
      const q = new URLSearchParams({ name });
      if (folder) q.set("parent", folder);
      return putFile(`/api/files/upload?${q}`, file, onProgress, signal);
    },
  };
}

function transferPlace() {
  const url = (name) => `/api/host/files/${encodeURIComponent(name)}`;
  return {
    id: "transfer", label: "Transfer area", icon: "inbox", canUpload: true, flat: true,
    root: null,
    async list() {
      const r = await api("GET", "/api/host/files");
      return {
        path: [],
        entries: r.files.map((f) => ({ ref: f.name, key: f.name, name: f.name, kind: "file", size: f.size, modified: f.modified_unix * 1000 })),
        footer: `${fmtSize(r.used_bytes)} of ${fmtSize(r.max_total_bytes)} used · not encrypted · shared with the This computer page`,
      };
    },
    url(e, inline) { return url(e.name) + (inline ? "?inline=true" : ""); },
    async remove(e) { await api("DELETE", url(e.name)); },
    upload(_folder, name, file, onProgress, signal) { return putFile(url(name), file, onProgress, signal); },
  };
}

/** A host folder through the File System Access API (Chrome, Edge). Refs are handles. */
function hostPlace(rootHandle) {
  async function freeName(dir, name, isDir) {
    const exists = async (n) => {
      try { await (isDir ? dir.getDirectoryHandle(n) : dir.getFileHandle(n)); return true; }
      catch { return false; }
    };
    if (!(await exists(name))) return name;
    const i = name.lastIndexOf(".");
    const [stem, ext] = !isDir && i > 0 ? [name.slice(0, i), name.slice(i)] : [name, ""];
    for (let n = 1; n < 1000; n++) {
      const c = `${stem} (${n})${ext}`;
      if (!(await exists(c))) return c;
    }
    throw new Error(`Too many copies of “${name}”.`);
  }
  return {
    id: "host", label: "This computer", icon: "laptop", canMkdir: true, canRename: false, writable: true,
    root: rootHandle, rootName: rootHandle.name,
    async list(dir, parents) {
      const entries = [];
      for await (const [name, handle] of dir.entries()) {
        if (handle.kind === "directory") {
          entries.push({ ref: handle, key: `d:${name}`, name, kind: "folder", size: null, modified: null, parent: dir });
        } else {
          let size = null, modified = null;
          try { const f = await handle.getFile(); size = f.size; modified = f.lastModified; } catch { /* locked or gone */ }
          entries.push({ ref: handle, key: `f:${name}`, name, kind: "file", size, modified, parent: dir });
        }
      }
      entries.sort((a, b) => (a.kind !== b.kind ? (a.kind === "folder" ? -1 : 1) : a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true })));
      return { path: parents.map((d) => ({ ref: d, name: d.name })), entries, footer: "On this computer · Sidecar sees only this folder, and only while this page is open" };
    },
    async file(e) { return e.ref.getFile(); },
    async view(e) {
      const type = viewable(e.name);
      const f = await e.ref.getFile();
      const url = URL.createObjectURL(new Blob([f], { type }));
      window.open(url, "_blank", "noopener");
      setTimeout(() => URL.revokeObjectURL(url), 60000);
    },
    async mkdir(dir, name, renameIfTaken) {
      if (!renameIfTaken) {
        try { await dir.getDirectoryHandle(name); throw new ApiError(`There's already something called “${name}” in that folder.`, 409); }
        catch (e) { if (e instanceof ApiError) throw e; }
      }
      return dir.getDirectoryHandle(await freeName(dir, name, true), { create: true });
    },
    async remove(e) { await e.parent.removeEntry(e.name, { recursive: true }); },
    /** Saves a download (a fetch Response) into `dir` under a free name. */
    async save(dir, name, res, onProgress, signal) {
      const fh = await dir.getFileHandle(await freeName(dir, name, false), { create: true });
      const w = await fh.createWritable();
      const total = Number(res.headers.get("content-length")) || 0;
      let done = 0;
      const counter = new TransformStream({ transform(chunk, ctl) { done += chunk.byteLength; if (total && onProgress) onProgress(done / total); ctl.enqueue(chunk); } });
      try {
        await res.body.pipeThrough(counter).pipeTo(w, { signal });
      } catch (e) {
        try { await dir.removeEntry(fh.name); } catch { /* already gone */ }
        throw signal && signal.aborted ? new ApiError("Stopped.", 0, { code: "aborted" }) : e;
      }
    },
  };
}

/** Files the owner picked in a browser without folder access. Read-only; saving downloads. */
function pickedPlace(files) {
  // Folder picks carry their path in webkitRelativePath: build a tree from it.
  let root = { name: "Picked files", dirs: new Map(), files: [] };
  for (const f of files) {
    const parts = (f.webkitRelativePath || f.name).split("/");
    let node = root;
    for (const p of parts.slice(0, -1)) {
      if (!node.dirs.has(p)) node.dirs.set(p, { name: p, dirs: new Map(), files: [] });
      node = node.dirs.get(p);
    }
    node.files.push(f);
  }
  // A picked folder: show its contents, under its own name.
  if (!root.files.length && root.dirs.size === 1) root = [...root.dirs.values()][0];
  return {
    id: "host", label: "This computer", icon: "laptop", picked: true,
    root, rootName: root.name,
    async list(node, parents) {
      const entries = [
        ...[...node.dirs.values()].map((d) => ({ ref: d, key: `d:${d.name}`, name: d.name, kind: "folder", size: null, modified: null })),
        ...node.files.map((f, i) => ({ ref: f, key: `f:${i}:${f.name}`, name: f.name, kind: "file", size: f.size, modified: f.lastModified })),
      ].sort((a, b) => (a.kind !== b.kind ? (a.kind === "folder" ? -1 : 1) : a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true })));
      return { path: parents.map((d) => ({ ref: d, name: d.name })), entries, footer: "Files you picked · copies to this side are downloaded" };
    },
    async file(e) { return e.ref; },
    async view(e) {
      const url = URL.createObjectURL(new Blob([e.ref], { type: viewable(e.name) }));
      window.open(url, "_blank", "noopener");
      setTimeout(() => URL.revokeObjectURL(url), 60000);
    },
  };
}

/** The host before a folder is chosen. It can still receive copies (as downloads). */
function hostNothingPlace() {
  return { id: "host", label: "This computer", icon: "laptop", empty: true, root: null, async list() { return { path: [], entries: [] }; } };
}

// ---- the page

function renderFiles(main) {
  const status = h("div", { class: "files-progress", hidden: true, role: "status", "aria-live": "polite" });
  const left = filePane("vault");
  const right = filePane("host");
  left.other = right; right.other = left;
  const info = fold("files-about", "How Sidecar keeps your files",
    h("dl", { class: "facts" },
      h("dt", {}, "Sidecar"), h("dd", {}, "Encrypted with your vault key, names included. Locking the vault hides them."),
      h("dt", {}, "Transfer area"), h("dd", {}, "A plain drop box shared with the This computer page and LocalSend. Not encrypted, so move files to Sidecar to keep them."),
      h("dt", {}, "This computer"), h("dd", {},
        hasFolderAccess
          ? "Your browser asks before Sidecar can see a folder here, and Sidecar sees only that folder, only while this page is open."
          : "This browser can't open folders for Sidecar. Pick files or a folder to copy them in; copies to this computer go to your Downloads folder. Chrome and Edge can open folders.")));
  const card = h("section", { class: "card files-card", "aria-label": "Files" },
    h("div", { class: "file-panes" }, left.el, right.el), status, info);
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, "Files"),
      h("p", { class: "muted" }, "Your files on Sidecar, and on this computer when the browser allows it."))),
    sections(card)));

  // One copy at a time; the progress strip below the panes shows it.
  let job = null;
  function progress(text, frac) {
    status.hidden = false;
    const bar = h("div", { class: "files-bar" }, h("span", { style: undefined }));
    bar.firstChild.style.width = `${Math.round((frac || 0) * 100)}%`;
    status.replaceChildren(h("span", { class: "files-progress-text" }, text), bar,
      h("button", { type: "button", class: "ghost small", onclick: () => job && job.abort() }, "Stop"));
  }
  function done(msg) { status.hidden = true; status.replaceChildren(); if (msg) toast(msg); }

  async function run(label, fn) {
    if (job) { toast("Wait for the copy in progress to finish."); return; }
    job = new AbortController();
    try { await fn(job.signal); }
    catch (e) { if (!(e.body && e.body.code === "aborted")) toast(e.message || String(e)); else toast("Stopped."); }
    finally { job = null; done(); left.refresh(); right.refresh(); }
  }

  /** Copy (or move, within Sidecar) the selection of `from` into the folder open in `to`. */
  function copy(from, to, items) {
    return run("copy", async (signal) => {
      const src = from.place, dst = to.place;
      let n = 0, skipped = 0;
      const total = items.length;
      async function one(item, folder) {
        if (signal.aborted) throw new ApiError("Stopped.", 0, { code: "aborted" });
        if (item.kind === "folder") {
          if (!dst.canMkdir || src.flat) { skipped++; return; }
          const sub = await dst.mkdir(folder, item.name, true);
          const parents = [];
          const { entries } = await src.list(item.ref, parents);
          for (const c of entries) await one(c, sub);
          return;
        }
        n++;
        const tick = (f) => progress(total > 1 || item !== items[0] ? `Copying ${item.name} (file ${n})` : `Copying ${item.name}`, f);
        tick(0);
        if (src.id === "transfer" && dst.id === "vault") {
          await api("POST", "/api/files/from-transfer", { name: item.name, parent: folder });
        } else if (src.id === "vault" && dst.id === "transfer") {
          await api("POST", `/api/files/${encodeURIComponent(item.ref)}/to-transfer`);
        } else if (dst.id === "host" && !dst.writable) {
          downloadUrl(src.url(item, false));
        } else if (dst.id === "host") {
          const res = await fetch(src.url(item, false), { credentials: "same-origin", signal });
          if (!res.ok) throw new ApiError(`Sidecar couldn't read “${item.name}” (${res.status}).`, res.status);
          await dst.save(folder, item.name, res, tick, signal);
        } else if (src.id === "host") {
          await dst.upload(folder, item.name, await src.file(item), tick, signal);
        } else {
          throw new ApiError("Copying between these two places isn't possible.", 0);
        }
      }
      for (const item of items) await one(item, to.folder);
      const where = dst.id === "host" && !dst.writable ? "your Downloads folder" : to.where();
      done(`Copied ${n} file${n === 1 ? "" : "s"} to ${where}.${skipped ? ` ${skipped} folder${skipped === 1 ? "" : "s"} skipped: the transfer area holds files only.` : ""}`);
    });
  }

  function move(from, to, items) {
    return run("move", async () => {
      for (const item of items) await from.place.move(item, to.folder);
      toast(`Moved ${items.length} item${items.length === 1 ? "" : "s"} to ${to.where()}.`);
    });
  }

  /** Files dropped from the desktop, or chosen with Upload. */
  function upload(pane, files) {
    const list = [...files];
    if (!list.length) return;
    return run("upload", async (signal) => {
      let n = 0;
      for (const f of list) {
        n++;
        await pane.place.upload(pane.folder, f.name, f, (fr) => progress(`Uploading ${f.name} (${n} of ${list.length})`, fr), signal);
      }
      toast(`Uploaded ${n} file${n === 1 ? "" : "s"} to ${pane.where()}.`);
    });
  }

  function filePane(start) {
    const pane = { place: null, folder: null, parents: [], entries: [], selected: new Set(), other: null };
    const switcher = h("div", { class: "segmented", role: "group", "aria-label": "Place" });
    const crumbs = h("div", { class: "crumbs", role: "navigation", "aria-label": "Folder" });
    const tools = h("div", { class: "row file-tools" });
    const selbar = h("div", { class: "file-selbar", hidden: true });
    const body = h("div", { class: "file-body" });
    const foot = h("div", { class: "meta file-foot" });
    const fileInput = h("input", { type: "file", multiple: true, hidden: true, onchange: () => { upload(pane, fileInput.files); fileInput.value = ""; } });
    pane.el = h("div", { class: "file-pane" }, h("div", { class: "file-head" }, switcher, tools), crumbs, selbar, body, foot, fileInput);

    const places = [["vault", "Sidecar", "hard-drive"], ["transfer", "Transfer area", "inbox"], ["host", "This computer", "laptop"]];
    const hostState = { place: null };

    function where() {
      const p = pane.place;
      const trail = pane.trail || [];
      const tail = trail.length ? trail[trail.length - 1].name : (p.rootName || "");
      return tail ? `${p.label} › ${tail}` : p.label;
    }
    pane.where = where;

    async function setPlace(id) {
      if (id === "vault") pane.place = vaultPlace();
      else if (id === "transfer") pane.place = transferPlace();
      else pane.place = hostState.place || hostNothingPlace();
      pane.folder = pane.place.root;
      pane.trail = [];
      pane.parents = pane.place.id === "host" && pane.place.root ? [pane.place.root] : [];
      switcher.replaceChildren(...places.map(([pid, label, ic]) => h("button", {
        type: "button", "aria-pressed": String(pid === id), onclick: () => setPlace(pid),
      }, icon(ic), label)));
      await refresh();
    }

    function setHost(place) {
      hostState.place = place;
      setPlace("host");
    }

    async function openHostFolder(handle) {
      try {
        if (!handle) {
          handle = await window.showDirectoryPicker({ id: "sidecar-files", mode: "readwrite" });
        } else if ((await handle.requestPermission({ mode: "readwrite" })) !== "granted") {
          return;
        }
        hostMemory.set(handle);
        setHost(hostPlace(handle));
      } catch (e) {
        if (e && e.name === "AbortError") return; // closed the picker
        toast(e.message || String(e));
      }
    }

    async function hostEmpty() {
      const pickFolder = h("input", { type: "file", webkitdirectory: true, hidden: true, onchange: () => pickFolder.files.length && setHost(pickedPlace(pickFolder.files)) });
      const pickFiles = h("input", { type: "file", multiple: true, hidden: true, onchange: () => pickFiles.files.length && setHost(pickedPlace(pickFiles.files)) });
      const remembered = hasFolderAccess ? await hostMemory.get() : null;
      const actions = hasFolderAccess
        ? [h("button", { type: "button", onclick: () => openHostFolder(null) }, icon("folder-open"), "Open a folder"),
          remembered ? h("button", { type: "button", class: "ghost", onclick: () => openHostFolder(remembered) }, `Reopen “${remembered.name}”`) : null]
        : [h("button", { type: "button", onclick: () => pickFolder.click() }, icon("folder-open"), "Choose a folder"),
          h("button", { type: "button", class: "ghost", onclick: () => pickFiles.click() }, "Choose files")];
      body.replaceChildren(h("div", { class: "file-empty" },
        icon("laptop", "sc-icon--lg"),
        h("p", {}, hasFolderAccess
          ? "Open a folder on this computer to browse it here. Your browser asks first, and Sidecar sees only that folder."
          : "This browser can't open folders for Sidecar, but you can pick files or a folder to copy in. Files copied here are downloaded."),
        h("div", { class: "row" }, actions), pickFolder, pickFiles));
      foot.textContent = hasFolderAccess ? "" : "Copies to this side go to your Downloads folder.";
    }

    async function refresh() {
      const p = pane.place;
      if (!p) return;
      pane.selected.clear();
      renderTools();
      if (p.id === "vault") {
        await vault.refresh().catch(() => {});
        if (vault.state !== "unlocked") {
          crumbs.replaceChildren(); foot.textContent = ""; renderSel();
          body.replaceChildren(vaultGate(() => refresh()));
          return;
        }
      }
      if (p.empty) { crumbs.replaceChildren(); renderSel(); return hostEmpty(); }
      if (!body.firstChild || body.querySelector(".gate, .file-empty")) body.replaceChildren(skeleton(4));
      try {
        const r = await p.list(pane.folder, pane.parents);
        if (pane.place !== p) return; // switched while loading
        pane.entries = r.entries;
        pane.trail = r.path;
        foot.textContent = r.footer || "";
        renderCrumbs(r.path);
        renderList();
      } catch (e) {
        if (e.status === 404 && pane.folder !== p.root) { pane.folder = p.root; pane.parents = p.root ? [p.root] : []; return refresh(); }
        body.replaceChildren(errorBox(e));
      }
    }
    pane.refresh = () => refresh();

    function go(ref, parents) {
      pane.folder = ref;
      pane.parents = parents;
      refresh();
    }

    function renderCrumbs(path) {
      const p = pane.place;
      const items = [];
      const rootLabel = p.id === "host" ? (p.rootName || p.label) : p.label;
      // Host paths are handles from the root down; Sidecar paths are folder entries.
      const trail = p.id === "host" ? path.slice(1) : path;
      items.push(trail.length
        ? h("button", { type: "button", class: "link", onclick: () => go(p.root, p.root ? [p.root] : []) }, rootLabel)
        : h("span", { "aria-current": "page" }, rootLabel));
      trail.forEach((c, i) => {
        items.push(icon("chevron-right", "crumb-sep"));
        const last = i === trail.length - 1;
        const parents = p.id === "host" ? path.slice(0, i + 2).map((x) => x.ref) : [];
        items.push(last ? h("span", { "aria-current": "page" }, c.name)
          : h("button", { type: "button", class: "link", onclick: () => go(c.ref, parents) }, c.name));
      });
      crumbs.replaceChildren(...items);
    }

    function up() {
      const p = pane.place;
      if (p.id === "host" || p.picked) {
        if (pane.parents.length <= 1) return;
        const parents = pane.parents.slice(0, -1);
        go(parents[parents.length - 1], parents);
      } else if (pane.folder) {
        api("GET", `/api/files?folder=${encodeURIComponent(pane.folder)}`).then((r) => {
          go(r.folder.parent || null, []);
        }).catch((e) => toast(e.message));
      }
    }

    function renderTools() {
      const p = pane.place;
      const atRoot = p.id === "host" || p.picked ? pane.parents.length <= 1 : !pane.folder;
      tools.replaceChildren(...[
        p.flat || p.empty || (p.id === "vault" && vault.state !== "unlocked") ? null : iconButton("corner-left-up", "Up one folder", up, atRoot),
        p.canMkdir && !p.empty && (p.id !== "vault" || vault.state === "unlocked") ? iconButton("folder-plus", "New folder", newFolder) : null,
        p.canUpload && (p.id !== "vault" || vault.state === "unlocked") ? iconButton("upload", "Upload files from this computer", () => fileInput.click()) : null,
        p.id === "host" && !p.empty ? iconButton("x", hasFolderAccess ? "Close this folder" : "Clear picked files", () => { hostState.place = null; setPlace("host"); }) : null,
        p.empty ? null : iconButton("refresh-cw", "Refresh", () => refresh())].filter(Boolean));
    }

    function iconButton(ic, label, onclick, disabled) {
      return h("button", { type: "button", class: "ghost small icon-only", title: label, "aria-label": label, onclick, disabled: !!disabled }, icon(ic));
    }

    function renderList() {
      const p = pane.place;
      if (!pane.entries.length) {
        body.replaceChildren(h("div", { class: "file-empty" },
          icon(p.id === "transfer" ? "inbox" : "folder-open", "sc-icon--lg"),
          h("p", {}, p.id === "transfer" ? "The transfer area is empty."
            : p.picked ? "Nothing here."
            : p.canUpload ? "This folder is empty. Drop files here, or copy them from the other side." : "This folder is empty.")));
        renderSel();
        return;
      }
      const all = h("input", { type: "checkbox", "aria-label": "Select all", onchange: () => {
        pane.selected.clear();
        if (all.checked) for (const e of pane.entries) pane.selected.add(e.key);
        renderList();
      } });
      all.checked = pane.selected.size === pane.entries.length;
      all.indeterminate = pane.selected.size > 0 && !all.checked;
      const rows = pane.entries.map((e) => row(e));
      body.replaceChildren(h("div", { class: "file-list-head meta" }, all, h("span", {}, "Name"), h("span", { class: "file-size" }, "Size"), h("span", { class: "file-date" }, "Modified"), h("span", {})),
        h("ul", { class: "file-list", "aria-label": `Files in ${where()}` }, rows));
      renderSel();
    }

    function row(e) {
      const p = pane.place;
      const check = h("input", { type: "checkbox", "aria-label": `Select ${e.name}`, onchange: () => {
        if (check.checked) pane.selected.add(e.key); else pane.selected.delete(e.key);
        renderList();
      } });
      check.checked = pane.selected.has(e.key);
      const name = h("button", { type: "button", class: "file-name", title: e.name, onclick: () => openEntry(e) },
        icon(fileIcon(e)), h("span", { class: "name" }, e.name));
      const actions = h("div", { class: "file-actions" },
        e.kind === "file" && p.url ? iconButton("download", `Download ${e.name}`, () => downloadUrl(p.url(e, false))) : null,
        p.canRename ? iconButton("pencil", `Rename ${e.name}`, () => rename(li, e)) : null,
        p.remove ? deleteButton(e) : null);
      const li = h("li", { class: pane.selected.has(e.key) ? "selected" : undefined },
        check, name,
        h("span", { class: "meta file-size" }, e.kind === "folder" ? "" : fmtSize(e.size)),
        h("span", { class: "meta file-date" }, fmtDate(e.modified)),
        actions);
      return li;
    }

    function openEntry(e) {
      const p = pane.place;
      if (e.kind === "folder") {
        if (p.id === "host" || p.picked) go(e.ref, [...pane.parents, e.ref]);
        else go(e.ref, []);
        return;
      }
      if (!viewable(e.name)) {
        if (p.url) downloadUrl(p.url(e, false));
        else toast(`Sidecar can't show “${e.name}”. Open it from this computer's own file explorer.`);
        return;
      }
      if (p.url) window.open(p.url(e, true), "_blank", "noopener");
      else p.view(e).catch((err) => toast(err.message));
    }

    function deleteButton(e) {
      const b = iconButton("trash-2", `Delete ${e.name}`, async () => {
        // Two clicks: the first arms the button, as in Notes. No browser dialog.
        if (b.dataset.armed !== "1") {
          b.dataset.armed = "1";
          b.classList.add("armed");
          b.replaceChildren(icon("trash-2"), e.kind === "folder" ? "Delete folder?" : "Delete?");
          setTimeout(() => { if (b.isConnected) { b.dataset.armed = ""; b.classList.remove("armed"); b.replaceChildren(icon("trash-2")); } }, 4000);
          return;
        }
        try {
          await pane.place.remove(e);
          toast(`Deleted “${e.name}”.`);
        } catch (err) { toast(err.message); }
        refresh();
        if (pane.other.place && pane.other.place.id === pane.place.id) pane.other.refresh();
      });
      return b;
    }

    function inlineName(initial, onSave, onCancel) {
      const input = h("input", { type: "text", value: initial, "aria-label": "Name", maxlength: "200" });
      let finished = false;
      const finish = async (save) => {
        if (finished) return;
        finished = true;
        if (save && input.value.trim() && input.value.trim() !== initial) {
          try { await onSave(input.value.trim()); }
          catch (err) { toast(err.message); finished = false; input.focus(); return; }
        } else onCancel();
      };
      input.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") { ev.preventDefault(); finish(true); }
        if (ev.key === "Escape") { ev.preventDefault(); finish(false); }
      });
      input.addEventListener("blur", () => finish(true));
      // Call once the input is in the page.
      input.start = () => { input.focus(); const dot = initial.lastIndexOf("."); input.setSelectionRange(0, dot > 0 ? dot : initial.length); };
      return input;
    }

    function rename(li, e) {
      const slot = li.querySelector(".file-name");
      const input = inlineName(e.name, async (name) => {
        await pane.place.rename(e, name);
        refresh();
      }, () => refresh());
      slot.replaceWith(h("div", { class: "file-name editing" }, icon(fileIcon(e)), input));
      input.start();
    }

    function newFolder() {
      const list = body.querySelector(".file-list") || (() => { const ul = h("ul", { class: "file-list" }); body.replaceChildren(ul); return ul; })();
      const input = inlineName("", async (name) => {
        await pane.place.mkdir(pane.folder, name, false);
        refresh();
      }, () => refresh());
      input.placeholder = "Folder name";
      list.prepend(h("li", { class: "selected" }, h("span"), h("div", { class: "file-name editing" }, icon("folder"), input), h("span"), h("span"), h("span")));
      input.start();
    }

    function renderSel() {
      const n = pane.selected.size;
      selbar.hidden = n === 0;
      if (!n) { selbar.replaceChildren(); return; }
      const items = pane.entries.filter((e) => pane.selected.has(e.key));
      const other = pane.other;
      const op = other.place;
      const p = pane.place;
      let target = null;
      if (op && p.id === "vault" && op.id === "vault") {
        target = h("button", { type: "button", class: "small", onclick: () => move(pane, other, items) }, icon("folder-input"), `Move to ${other.where()}`);
      } else if (op && !(p.id === "host" && op.id === "host") && !(p.id === "transfer" && op.id === "transfer") &&
                 !(op.id === "vault" && vault.state !== "unlocked")) {
        const dest = op.id === "host" && !op.writable ? "Downloads" : other.where();
        target = h("button", { type: "button", class: "small", onclick: () => copy(pane, other, items) }, icon("copy"), `Copy to ${dest}`);
      }
      const del = p.remove ? h("button", { type: "button", class: "danger small", onclick: async () => {
        if (del.dataset.armed !== "1") {
          del.dataset.armed = "1";
          del.textContent = `Delete ${n} item${n === 1 ? "" : "s"}?`;
          setTimeout(() => { if (del.isConnected) { del.dataset.armed = ""; del.textContent = "Delete"; } }, 4000);
          return;
        }
        let failed = 0;
        for (const e of items) { try { await p.remove(e); } catch { failed++; } }
        toast(failed ? `${failed} item${failed === 1 ? "" : "s"} couldn't be deleted.` : `Deleted ${n} item${n === 1 ? "" : "s"}.`);
        refresh();
      } }, "Delete") : null;
      selbar.replaceChildren(...[h("span", { class: "meta" }, `${n} selected`), target,
        p.id === "host" && op && op.id === "host" ? h("span", { class: "meta" }, "Pick Sidecar on the other side to copy.") : null,
        del, h("button", { type: "button", class: "ghost small", onclick: () => { pane.selected.clear(); renderList(); } }, "Clear")].filter(Boolean));
    }

    // Files dragged in from the desktop upload into Sidecar places.
    pane.el.addEventListener("dragover", (ev) => {
      if (!pane.place || !pane.place.canUpload || !ev.dataTransfer || ![...ev.dataTransfer.types].includes("Files")) return;
      ev.preventDefault();
      pane.el.classList.add("drop");
    });
    pane.el.addEventListener("dragleave", (ev) => { if (!pane.el.contains(ev.relatedTarget)) pane.el.classList.remove("drop"); });
    pane.el.addEventListener("drop", (ev) => {
      pane.el.classList.remove("drop");
      if (!pane.place || !pane.place.canUpload) return;
      ev.preventDefault();
      const files = [...ev.dataTransfer.files].filter((f) => f.size > 0 || f.type);
      if (!files.length) { toast("Drop files, not folders. To copy a folder, open it on the other side."); return; }
      upload(pane, files);
    });

    // Re-render when the vault locks or unlocks elsewhere.
    const onVault = () => { if (pane.place && pane.place.id === "vault") refresh(); else renderSel(); };
    vault.listeners.add(onVault);
    pane.dispose = () => vault.listeners.delete(onVault);

    setPlace(start);
    return pane;
  }

  return () => { if (job) job.abort(); left.dispose(); right.dispose(); };
}

// ------------------------------------------------------------------ start

document.addEventListener("DOMContentLoaded", () => {
  $("#lock-btn").addEventListener("click", async () => {
    // Save any open note before the key goes away.
    if (cleanup) { try { await cleanup(); } catch { /* ignore */ } cleanup = null; }
    await lockVault();
    navigate();
  });
  theme.load().catch(() => { /* keep the cached theme */ });
  api("GET", "/api/me").then((me) => { $("#who").textContent = me.name || me.user || ""; }).catch(() => {});
  vault.refresh().catch(() => {});
  statusBar.start();
  window.addEventListener("hashchange", () => { if (!gone) navigate(); });
  startHeartbeat();
  navigate();
  // Lets the browser offer "Install app" (taskbar icon, own window). Needs a trusted HTTPS
  // certificate; with the prototype's local certificate the browser just skips it.
  if ("serviceWorker" in navigator) navigator.serviceWorker.register("/sw.js").catch(() => {});
});
