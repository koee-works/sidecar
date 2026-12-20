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
      h("p", { class: "muted" }, `Notes are encrypted. Unlock the vault to open them. It locks again after ${vault.idleMinutes} minutes without use.`),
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
  let renderTimer = null; // live preview in split view
  let renderSeq = 0;      // drops preview answers that arrive out of order
  let mode = NOTES_VIEWS.includes(localStorage.getItem("sidecar.notes.view")) ? localStorage.getItem("sidecar.notes.view") : "edit";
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
        h("div", { class: "p" },
          h("span", { class: "when" }, timeAgo(n.updated)),
          n.preview ? h("span", {}, n.preview) : null)))));
    if (!shown.length) {
      list.append(h("li", { class: "empty" },
        h("div", { class: "p" }, q ? "No notes match." : "No notes yet. Start one with New note.")));
    }
  }

  function emptyEditor() {
    editorPane.replaceChildren(h("div", { class: "empty-editor" },
      icon("notebook-pen", "sc-icon--lg"),
      h("p", {}, notes.length ? "Pick a note, or start a new one." : "Your notes live here, encrypted on the Sidecar."),
      h("button", { type: "button", onclick: createNote }, icon("plus"), "New note")));
  }

  const saveState = h("span", { class: "save-state", "aria-live": "polite" });
  const counts = h("span", { class: "counts" });
  const title = h("input", { type: "text", class: "title", placeholder: "Untitled", "aria-label": "Title", maxlength: "200" });
  const body = h("textarea", { class: "body", id: "note-body", "aria-label": "Note text", placeholder: "Write in markdown, or use the toolbar above…", spellcheck: "true" });
  const preview = h("div", { class: "prose", "aria-label": "Preview" });
  const viewBtns = {
    edit: h("button", { type: "button", onclick: () => setMode("edit") }, icon("pencil"), "Edit"),
    split: h("button", { type: "button", class: "split-only", onclick: () => setMode("split") }, icon("columns-2"), "Split"),
    preview: h("button", { type: "button", onclick: () => setMode("preview") }, icon("eye"), "Preview"),
  };
  const deleteBtn = h("button", { type: "button", class: "danger small", onclick: deleteNote }, icon("trash-2"), h("span", {}, "Delete"));
  const banner = h("div");
  const toolbar = formatToolbar(body);
  const panes = h("div", { class: "panes" });

  function editorView() {
    editorPane.dataset.mode = mode;
    panes.replaceChildren(...(mode === "preview" ? [preview] : mode === "split" ? [body, preview] : [body]));
    editorPane.replaceChildren(
      h("div", { class: "editor-bar" }, h("span", { class: "note-status" }, saveState, counts),
        h("div", { class: "segmented", role: "group", "aria-label": "View" }, ...Object.values(viewBtns)), deleteBtn),
      ...[banner, title, mode === "preview" ? null : toolbar.el, panes].filter(Boolean));
  }

  async function renderPreview() {
    const seq = ++renderSeq;
    if (!body.value.trim()) { preview.replaceChildren(h("p", { class: "muted" }, "Nothing to preview yet.")); return; }
    try {
      const r = await api("POST", "/api/markdown", { text: body.value });
      if (seq !== renderSeq) return;
      preview.innerHTML = r.html; // sanitised by the server
      // Task boxes in the preview tick the matching "- [ ]" in the text.
      preview.querySelectorAll('input[type="checkbox"]').forEach((box, i) => {
        box.disabled = false;
        box.setAttribute("aria-label", box.parentElement.textContent.trim() || "Task");
        box.addEventListener("change", () => {
          const next = toggleTask(body.value, i);
          if (next === null) return;
          body.value = next;
          markDirty();
          updateCounts();
        });
      });
    } catch (e) { if (seq === renderSeq) preview.replaceChildren(errorBox(e)); }
  }

  async function setMode(m) {
    mode = m;
    try { localStorage.setItem("sidecar.notes.view", m); } catch { /* ignore */ }
    for (const [k, b] of Object.entries(viewBtns)) b.setAttribute("aria-pressed", String(k === m));
    if (m !== "edit" && !preview.childNodes.length) preview.replaceChildren(h("p", { class: "muted" }, "Rendering…"));
    editorView();
    if (m !== "edit") await renderPreview();
    if (m !== "preview") { body.focus(); toolbar.sync(); }
  }

  function updateCounts() {
    const words = (body.value.match(/[\p{L}\p{N}]+(?:['’-][\p{L}\p{N}]+)*/gu) || []).length;
    counts.textContent = words === 1 ? "1 word" : `${words.toLocaleString()} words`;
  }

  function markDirty() {
    dirty = true;
    saveState.textContent = "Unsaved changes";
    clearTimeout(saveTimer);
    saveTimer = setTimeout(save, 800);
  }
  title.addEventListener("input", markDirty);
  title.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) { ev.preventDefault(); if (mode === "preview") setMode("edit"); else body.focus(); }
  });
  body.addEventListener("input", () => {
    markDirty();
    updateCounts();
    if (mode === "split") { clearTimeout(renderTimer); renderTimer = setTimeout(renderPreview, 300); }
  });
  // Split view: keep the preview roughly level with the text being edited.
  body.addEventListener("scroll", () => {
    if (mode !== "split") return;
    const range = body.scrollHeight - body.clientHeight;
    preview.scrollTop = range > 0 ? (body.scrollTop / range) * (preview.scrollHeight - preview.clientHeight) : 0;
  });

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
        h("button", { type: "button", class: "small", onclick: () => { banner.replaceChildren(); load(latest); setMode(mode); } }, "Load their version"),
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
    updateCounts();
    preview.replaceChildren();
    banner.replaceChildren();
    editorView();
    renderList();
  }

  async function open(id) {
    if (current && current.id === id) return;
    await save();
    try {
      load(await api("GET", `/api/notes/${id}`));
      await setMode(mode);
    } catch (e) { toast(e.message); }
  }

  async function createNote() {
    await save();
    try {
      const n = await api("POST", "/api/notes", { title: "", body: "" });
      notes.unshift({ id: n.id, title: n.title, preview: "", updated: n.updated });
      load(n);
      await setMode(mode === "preview" ? "edit" : mode);
      title.focus();
    } catch (e) { toast(e.message); }
  }

  async function deleteNote() {
    if (!current) return;
    const name = current.title || "Untitled";
    const label = deleteBtn.querySelector("span");
    // Two-step confirm inside the page instead of a browser dialog.
    if (deleteBtn.dataset.armed !== "1") {
      deleteBtn.dataset.armed = "1";
      label.textContent = `Delete “${name.length > 24 ? name.slice(0, 24) + "…" : name}”?`;
      setTimeout(() => { deleteBtn.dataset.armed = ""; label.textContent = "Delete"; }, 4000);
      return;
    }
    deleteBtn.dataset.armed = "";
    label.textContent = "Delete";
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
      clearTimeout(renderTimer);
      toolbar.destroy();
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("beforeunload", onUnload);
    },
  };
}

function firstLine(body) {
  // Keep in step with preview() in src/notes.rs.
  const line = body.split("\n").map(previewLine).find((l) => l) || "";
  return line.length > 120 ? line.slice(0, 120) + "…" : line;
}

function previewLine(raw) {
  const l = raw.trim();
  if (/^(```|~~~)/.test(l) || /^[-*_|:=\s]+$/.test(l)) return ""; // fences, rules, table rules
  return l.replace(/^[#>\s]+/, "")
    .replace(/^(?:[-*+]|\d+[.)])\s+/, "")
    .replace(/^\[[ xX]\]\s+/, "")
    .replace(/\*\*|__|~~|`/g, "")
    .trim();
}

// ------------------------------------------------------------------ notes: formatting
//
// The toolbar and shortcuts edit the markdown text directly, so the note stays plain
// markdown. Each command is a pure function of (text, selection start, selection end) that
// returns one replacement { from, to, text, selStart, selEnd }; applyEdit() makes it through
// the browser's own editing so Ctrl+Z still undoes it.

const NOTES_VIEWS = ["edit", "split", "preview"];
const IS_MAC = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
const LIST_RE = /^(\s*)((?:[-*+]|(\d+)([.)]))\s+)(\[[ xX]\]\s+)?/;

/** Shortcut text for tooltips, e.g. "Ctrl+B" or "⌘B". */
function keyLabel(k) {
  if (!k) return "";
  return IS_MAC
    ? k.replace("Mod+", "⌘").replace("Shift+", "⇧").replace("Alt+", "⌥")
    : k.replace("Mod+", "Ctrl+");
}

const FORMAT_COMMANDS = [
  { id: "h1", icon: "heading-1", label: "Heading 1", key: "Mod+Alt+1", code: "Digit1", run: (v, s, e) => fmtHeading(v, s, e, 1) },
  { id: "h2", icon: "heading-2", label: "Heading 2", key: "Mod+Alt+2", code: "Digit2", run: (v, s, e) => fmtHeading(v, s, e, 2) },
  { id: "h3", icon: "heading-3", label: "Heading 3", key: "Mod+Alt+3", code: "Digit3", run: (v, s, e) => fmtHeading(v, s, e, 3) },
  null,
  { id: "bold", icon: "bold", label: "Bold", key: "Mod+B", code: "KeyB", run: (v, s, e) => fmtWrap(v, s, e, "**") },
  { id: "italic", icon: "italic", label: "Italic", key: "Mod+I", code: "KeyI", run: (v, s, e) => fmtWrap(v, s, e, "_") },
  { id: "strike", icon: "strikethrough", label: "Strikethrough", key: "Mod+Shift+X", code: "KeyX", run: (v, s, e) => fmtWrap(v, s, e, "~~") },
  { id: "code", icon: "code", label: "Inline code", key: "Mod+E", code: "KeyE", run: (v, s, e) => fmtWrap(v, s, e, "`") },
  { id: "link", icon: "link", label: "Link", key: "Mod+K", code: "KeyK", run: fmtLink },
  null,
  { id: "ul", icon: "list", label: "Bulleted list", key: "Mod+Shift+8", code: "Digit8", run: (v, s, e) => fmtList(v, s, e, "ul") },
  { id: "ol", icon: "list-ordered", label: "Numbered list", key: "Mod+Shift+7", code: "Digit7", run: (v, s, e) => fmtList(v, s, e, "ol") },
  { id: "task", icon: "list-todo", label: "Checklist", key: "Mod+Shift+9", code: "Digit9", run: (v, s, e) => fmtList(v, s, e, "task") },
  { id: "quote", icon: "text-quote", label: "Quote", key: "Mod+Shift+.", code: "Period", run: fmtQuote },
  null,
  { id: "codeblock", icon: "square-code", label: "Code block", run: fmtCodeBlock },
  { id: "table", icon: "table", label: "Table", run: fmtTable },
  { id: "rule", icon: "minus", label: "Divider", run: fmtRule },
];

/** The formatting toolbar for a textarea, plus its keyboard shortcuts and list editing. */
function formatToolbar(ta) {
  const buttons = [];
  const el = h("div", { class: "format-bar", role: "toolbar", "aria-label": "Formatting", "aria-controls": ta.id || null });
  let group = h("div", { class: "group" });
  el.append(group);
  for (const cmd of FORMAT_COMMANDS) {
    if (!cmd) { group = h("div", { class: "group" }); el.append(group); continue; }
    const tip = cmd.key ? `${cmd.label} (${keyLabel(cmd.key)})` : cmd.label;
    const b = h("button", {
      type: "button", class: "sc-btn sc-btn--icon sc-btn--sm", title: tip, "aria-label": cmd.label,
      "aria-keyshortcuts": cmd.key ? cmd.key.replace("Mod", IS_MAC ? "Meta" : "Control") : null,
      "aria-pressed": cmd.id === "codeblock" || cmd.id === "table" || cmd.id === "rule" ? null : "false",
      tabindex: buttons.length ? "-1" : "0",
      // Keep the text selection: a click shouldn't move focus off the textarea first.
      onmousedown: (ev) => ev.preventDefault(),
      onclick: () => run(cmd),
    }, icon(cmd.icon));
    b.dataset.cmd = cmd.id;
    buttons.push(b);
    group.append(b);
  }

  // One tab stop for the whole toolbar; arrow keys move along it.
  el.addEventListener("keydown", (ev) => {
    const i = buttons.indexOf(document.activeElement);
    if (i < 0) return;
    const to = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: buttons.length - 1 }[ev.key];
    if (to === undefined) return;
    ev.preventDefault();
    const j = (to + buttons.length) % buttons.length;
    buttons[i].tabIndex = -1;
    buttons[j].tabIndex = 0;
    buttons[j].focus();
  });

  function run(cmd) {
    applyEdit(ta, cmd.run(ta.value, ta.selectionStart, ta.selectionEnd));
    sync();
  }

  function sync() {
    const active = formatState(ta.value, ta.selectionStart, ta.selectionEnd);
    for (const b of buttons) if (b.hasAttribute("aria-pressed")) b.setAttribute("aria-pressed", String(active.has(b.dataset.cmd)));
  }

  ta.addEventListener("keydown", (ev) => {
    if (ev.isComposing) return;
    const mod = IS_MAC ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey;
    if (mod && !ev.getModifierState("AltGraph")) {
      const cmd = FORMAT_COMMANDS.find((c) => c && c.key && c.code === ev.code &&
        c.key.includes("Shift+") === ev.shiftKey && c.key.includes("Alt+") === ev.altKey);
      if (cmd) { ev.preventDefault(); run(cmd); }
      return;
    }
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    let edit = null;
    if (ev.key === "Enter" && !ev.shiftKey) edit = continueList(ta.value, ta.selectionStart, ta.selectionEnd);
    else if (ev.key === "Tab") edit = indentList(ta.value, ta.selectionStart, ta.selectionEnd, ev.shiftKey);
    if (edit) { ev.preventDefault(); applyEdit(ta, edit); sync(); }
  });

  // Pasting a web address over selected words makes them a link.
  ta.addEventListener("paste", (ev) => {
    const url = (ev.clipboardData && ev.clipboardData.getData("text/plain") || "").trim();
    const s = ta.selectionStart, e = ta.selectionEnd;
    const sel = ta.value.slice(s, e);
    if (s === e || sel.includes("\n") || !/^https?:\/\/\S+$/i.test(url) || /^https?:\/\//i.test(sel)) return;
    ev.preventDefault();
    const text = `[${sel}](${url})`;
    applyEdit(ta, { from: s, to: e, text, selStart: s + text.length, selEnd: s + text.length });
  });

  const onSelection = () => { if (document.activeElement === ta) sync(); };
  document.addEventListener("selectionchange", onSelection);
  ta.addEventListener("input", sync);

  return { el, sync, destroy() { document.removeEventListener("selectionchange", onSelection); } };
}

/** Replaces text through the browser's editing commands so the change can be undone. */
function applyEdit(ta, edit) {
  if (!edit) return;
  const want = ta.value.slice(0, edit.from) + edit.text + ta.value.slice(edit.to);
  ta.focus();
  ta.setSelectionRange(edit.from, edit.to);
  let ok = false;
  try {
    ok = edit.text ? document.execCommand("insertText", false, edit.text)
      : edit.from === edit.to || document.execCommand("delete", false);
  } catch { ok = false; }
  if (!ok || ta.value !== want) {
    ta.value = want; // no undo for this one, but the text is right
    ta.dispatchEvent(new Event("input", { bubbles: true }));
  }
  ta.setSelectionRange(edit.selStart, edit.selEnd);
}

/** Start and end of the whole lines the selection touches. */
function lineSpan(v, s, e) {
  const from = v.lastIndexOf("\n", s - 1) + 1;
  // A selection that ends right after a newline doesn't take in the next line.
  const endAt = e > s && v[e - 1] === "\n" ? e - 1 : e;
  const nl = v.indexOf("\n", endAt);
  return { from, to: nl < 0 ? v.length : nl };
}

/** Rewrites each selected line with fn(line, index); keeps the caret on its text. */
function mapLines(v, s, e, fn) {
  const { from, to } = lineSpan(v, s, e);
  const before = v.slice(from, to).split("\n");
  const after = before.map(fn);
  const text = after.join("\n");
  if (s === e && before.length === 1) {
    // Keep the caret next to the same character, or at the start of the text if it was in the marker.
    const shift = after[0].length - before[0].length;
    const caret = Math.max(from + linePrefixLen(after[0]), s + shift);
    return { from, to, text, selStart: Math.min(caret, from + text.length), selEnd: Math.min(caret, from + text.length) };
  }
  return { from, to, text, selStart: from, selEnd: from + text.length };
}

function linePrefixLen(line) {
  const m = line.match(/^(\s*(?:#{1,6}\s+|>\s?)?)/);
  const l = line.match(LIST_RE);
  return Math.max(m ? m[0].length : 0, l ? l[0].length : 0);
}

function fmtHeading(v, s, e, level) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  const all = lines.every((l) => new RegExp(`^#{${level}}\\s`).test(l));
  return mapLines(v, s, e, (l) => {
    const text = l.replace(/^#{1,6}\s+/, "");
    return all ? text : `${"#".repeat(level)} ${text}`;
  });
}

function listKind(line) {
  const m = line.match(LIST_RE);
  if (!m) return null;
  return m[5] ? "task" : m[3] ? "ol" : "ul";
}

function fmtList(v, s, e, kind) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  const filled = lines.filter((l) => l.trim());
  const all = filled.length > 0 && filled.every((l) => listKind(l) === kind);
  let n = 0;
  return mapLines(v, s, e, (l) => {
    if (!l.trim() && lines.length > 1) return l;
    const m = l.match(LIST_RE);
    const indent = m ? m[1] : l.match(/^\s*/)[0];
    const text = (m ? l.slice(m[0].length) : l.slice(indent.length)).replace(/^>\s?/, "");
    if (all) return indent + text;
    n += 1;
    return indent + (kind === "ol" ? `${n}. ` : kind === "task" ? "- [ ] " : "- ") + text;
  });
}

function fmtQuote(v, s, e) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  const all = lines.every((l) => /^>/.test(l) || (!l.trim() && lines.length > 1));
  return mapLines(v, s, e, (l) => (all ? l.replace(/^>\s?/, "") : `> ${l}`));
}

/** Bold, italic, strikethrough and inline code: wraps the selection or the word at the caret, or unwraps it. */
function fmtWrap(v, s, e, mark) {
  const m = mark.length;
  if (mark === "`" && v.slice(s, e).includes("\n")) return fmtCodeBlock(v, s, e);
  // Already wrapped, inside or just outside the selection: unwrap.
  const sel = v.slice(s, e);
  if (sel.length >= 2 * m && sel.startsWith(mark) && sel.endsWith(mark)) {
    const inner = sel.slice(m, -m);
    return { from: s, to: e, text: inner, selStart: s, selEnd: s + inner.length };
  }
  if (v.slice(s - m, s) === mark && v.slice(e, e + m) === mark && !(mark === "_" && v.slice(s - 2, s) === "__")) {
    return { from: s - m, to: e + m, text: sel, selStart: s - m, selEnd: e - m };
  }
  // No selection: take the word around the caret, if there is one.
  if (s === e) {
    const w = wordAt(v, s);
    if (w.from < w.to) {
      const word = v.slice(w.from, w.to);
      return { from: w.from, to: w.to, text: mark + word + mark, selStart: s + m, selEnd: s + m };
    }
    return { from: s, to: e, text: mark + mark, selStart: s + m, selEnd: s + m };
  }
  // Markdown ignores markers next to spaces, so leave the spaces outside.
  const lead = sel.match(/^\s*/)[0].length;
  const trail = sel.match(/\s*$/)[0].length;
  const core = sel.slice(lead, sel.length - trail);
  if (!core) return { from: s, to: e, text: sel + mark + mark, selStart: e + m, selEnd: e + m };
  const text = sel.slice(0, lead) + mark + core + mark + sel.slice(sel.length - trail);
  return { from: s, to: e, text, selStart: s + lead + m, selEnd: s + lead + m + core.length };
}

function wordAt(v, i) {
  const isWord = (c) => c !== undefined && /[\p{L}\p{N}_'’-]/u.test(c);
  let from = i, to = i;
  while (from > 0 && isWord(v[from - 1])) from--;
  while (to < v.length && isWord(v[to])) to++;
  return { from, to };
}

function fmtLink(v, s, e) {
  const sel = v.slice(s, e);
  if (/^(https?:\/\/|mailto:)\S+$/i.test(sel.trim())) {
    const text = `[](${sel.trim()})`;
    return { from: s, to: e, text, selStart: s + 1, selEnd: s + 1 };
  }
  const label = sel || "link text";
  const text = `[${label}](https://)`;
  // With words selected, select the address to type over; otherwise select the placeholder words.
  return sel
    ? { from: s, to: e, text, selStart: s + label.length + 3, selEnd: s + text.length - 1 }
    : { from: s, to: e, text, selStart: s + 1, selEnd: s + 1 + label.length };
}

/** Text to put before an inserted block so it starts on a line of its own (blank line first if asked). */
function blockLead(v, s, blank) {
  if (s === 0) return "";
  if (blank) return v.slice(Math.max(0, s - 2), s) === "\n\n" ? "" : v[s - 1] === "\n" ? "\n" : "\n\n";
  return v[s - 1] === "\n" ? "" : "\n";
}

function fmtCodeBlock(v, s, e) {
  const sel = v.slice(s, e);
  const lead = blockLead(v, s, false);
  const tail = e < v.length && v[e] !== "\n" ? "\n" : "";
  const fenced = sel.match(/^```[^\n]*\n([\s\S]*)\n```$/);
  if (fenced) return { from: s, to: e, text: fenced[1], selStart: s, selEnd: s + fenced[1].length };
  const inner = sel.replace(/\n$/, "");
  const text = `${lead}\`\`\`\n${inner}\n\`\`\`${tail}`;
  const at = s + lead.length + 4;
  return { from: s, to: e, text, selStart: at, selEnd: at + inner.length };
}

function fmtTable(v, s, e) {
  const lead = blockLead(v, s, true);
  const tail = e < v.length && v[e] !== "\n" ? "\n\n" : "\n";
  const text = `${lead}| Column | Column |\n| ------ | ------ |\n|        |        |${tail}`;
  const at = s + lead.length + 2;
  return { from: s, to: e, text, selStart: at, selEnd: at + 6 };
}

function fmtRule(v, s, e) {
  // A blank line first, or "---" would turn the line above into a heading.
  const lead = blockLead(v, s, true);
  const text = `${lead}---\n\n`;
  return { from: s, to: e, text, selStart: s + text.length, selEnd: s + text.length };
}

/** Enter in a list item starts the next item; Enter on an empty item ends the list. */
function continueList(v, s, e) {
  const from = v.lastIndexOf("\n", s - 1) + 1;
  const nl = v.indexOf("\n", s);
  const line = v.slice(from, nl < 0 ? v.length : nl);
  const quote = line.match(/^(\s*>\s?)/);
  const m = line.match(LIST_RE);
  const prefix = m ? m[0] : quote ? quote[0] : null;
  if (!prefix || s - from < prefix.length) return null;
  if (!line.slice(prefix.length).trim() && s === e) {
    // Empty item: drop the marker and leave the list.
    return { from, to: from + line.length, text: "", selStart: from, selEnd: from };
  }
  let next = prefix;
  if (m) {
    const marker = m[3] ? `${Number(m[3]) + 1}${m[4]} ` : m[2].trimEnd() + " ";
    next = m[1] + marker + (m[5] ? "[ ] " : "");
  }
  const text = "\n" + next;
  return { from: s, to: e, text, selStart: s + text.length, selEnd: s + text.length };
}

/** Tab and Shift+Tab nest and un-nest list items. Elsewhere Tab moves focus as usual. */
function indentList(v, s, e, out) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  if (!lines.some((l) => LIST_RE.test(l))) return null;
  // Nest under the item above: indent to where its text starts (2 for "- ", 3 for "1. ").
  const above = v.slice(0, Math.max(0, from - 1)).split("\n").reverse().find((l) => LIST_RE.test(l));
  const am = above && above.match(LIST_RE);
  const unit = am ? Math.max(2, am[2].length) : 2;
  return mapLines(v, s, e, (l) => {
    if (!LIST_RE.test(l)) return l;
    // A nested numbered item starts its own count.
    if (!out) return " ".repeat(unit) + l.replace(/^(\s*)\d+([.)])/, "$11$2");
    const lead = l.match(/^ */)[0].length;
    return l.slice(Math.min(lead, unit));
  });
}

/** Which toolbar buttons show as on for the current selection. */
function formatState(v, s, e) {
  const on = new Set();
  const line = v.slice(v.lastIndexOf("\n", s - 1) + 1).split("\n")[0];
  const hm = line.match(/^(#{1,3})\s/);
  if (hm) on.add(`h${hm[1].length}`);
  const kind = listKind(line);
  if (kind) on.add(kind);
  if (/^\s*>/.test(line)) on.add("quote");
  for (const [id, mark] of [["bold", "**"], ["italic", "_"], ["strike", "~~"], ["code", "`"]]) {
    if (inlineWrapped(v, s, e, mark)) on.add(id);
  }
  if (/\[[^\]\n]*$/.test(v.slice(Math.max(0, s - 200), s)) && /^[^[\n]*\]\([^)\n]*\)/.test(v.slice(s, s + 400))) on.add("link");
  return on;
}

/** Is the selection (or caret) inside a pair of `mark`s on the same line? */
function inlineWrapped(v, s, e, mark) {
  const ls = v.lastIndexOf("\n", s - 1) + 1;
  const le = v.indexOf("\n", e) < 0 ? v.length : v.indexOf("\n", e);
  const before = v.slice(ls, s);
  const after = v.slice(e, le);
  const count = (t) => {
    // "**" counts as bold, not as two italics; skip ** when looking for _.
    if (mark === "_") return (t.replace(/__/g, "").match(/(^|[^\p{L}\p{N}])_|_(?=[^\p{L}\p{N}]|$)/gu) || []).length;
    return t.split(mark).length - 1;
  };
  return count(before) % 2 === 1 && count(after) >= 1;
}

/** Ticks or unticks the n-th task item ("- [ ]") in the text, skipping code blocks. */
function toggleTask(v, n) {
  const lines = v.split("\n");
  let fence = null, seen = -1;
  for (let i = 0; i < lines.length; i++) {
    const f = lines[i].match(/^\s*(```|~~~)/);
    if (f) { fence = fence === null ? f[1] : fence === f[1] ? null : fence; continue; }
    if (fence) continue;
    const m = lines[i].match(LIST_RE);
    if (!m || !m[5]) continue;
    if (++seen !== n) continue;
    const at = m[1].length + m[2].length;
    const box = /x/i.test(m[5]) ? "[ ]" : "[x]";
    lines[i] = lines[i].slice(0, at) + box + lines[i].slice(at + 3);
    return lines.join("\n");
  }
  return null;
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
      if (n.captive_portal) {
        parts.push(h("p", { class: "warn" }, "This network wants you to sign in on a web page before it gives internet access. Open any website in a new tab to see it."));
      } else if (n.connectivity === "portal") {
        parts.push(h("p", { class: "warn" }, "This network wants you to sign in on a web page before it gives internet access."));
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
