// Vault state, the unlock / set-up gate in front of vault pages, recovery keys and locking.

import { $, api, h, icon, relabel, toast } from "./core.js";

export const vault = {
  state: null, // "uninitialized" | "locked" | "unlocked"
  mode: null, // "account" (the sign-in password) | "separate" | null before setup
  hasRecoveryKey: false,
  idleMinutes: 30,
  listeners: new Set(),
  set(state) {
    if (state === this.state) return;
    this.state = state;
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
export function recoveryKeyPanel(key, onDone, doneLabel = "Continue") {
  const copyBtn = h("button", { type: "button", class: "ghost", onclick: async () => {
    try { await navigator.clipboard.writeText(key); relabel(copyBtn, "check", "Copied"); }
    catch { relabel(copyBtn, "copy", "Select the key and copy it"); }
  } }, icon("copy"), "Copy");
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
    h("h2", {}, icon("key-round"), "Save your recovery key"),
    h("p", { class: "muted" }, "If you forget your password or reset the Sidecar, this key is the only way to open your notes and files. Nobody else has a copy."),
    h("p", { class: "recovery-key", "aria-label": "Recovery key" }, key),
    h("div", { class: "row no-print" },
      copyBtn,
      h("button", { type: "button", class: "ghost", onclick: download }, icon("download"), "Download"),
      h("button", { type: "button", class: "ghost", onclick: () => window.print() }, icon("printer"), "Print")),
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

let gates = 0; // keeps field ids apart when a page and the dialog both show a form

/**
 * Renders the setup, unlock or recovery form. Calls onOpen() once the vault is unlocked.
 * `bare` leaves out the card around it, for the dialog.
 */
export function vaultGate(onOpen, { bare = false } = {}) {
  const n = ++gates;
  const card = h("div", { class: bare ? "" : "card" });
  const view = h("div", { class: bare ? "" : "gate" }, card);
  if (vault.state === "uninitialized") createForm();
  else unlockForm();
  return view;

  function createForm() {
    const err = h("div", { class: "error-text", role: "alert" });
    const pass = h("input", { type: "password", id: `vault-pass-${n}`, autocomplete: "new-password", required: true });
    const again = h("input", { type: "password", id: `vault-pass2-${n}`, autocomplete: "new-password", required: true });
    const submit = h("button", { type: "submit" }, icon("vault"), "Create vault");
    const form = h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (!minLength(pass, err, "passphrase")) return;
      if (pass.value !== again.value) { err.textContent = "The two passphrases don't match."; again.focus(); return; }
      submit.disabled = true; relabel(submit, "vault", "Creating…");
      form.setAttribute("aria-busy", "true"); // the answer holds the recovery key: the dialog stays open for it
      try {
        const r = await api("POST", "/api/vault/setup", { passphrase: pass.value, mode: "separate" });
        pass.value = again.value = "";
        vault.mode = "separate"; vault.hasRecoveryKey = true;
        card.replaceChildren(recoveryKeyPanel(r.recovery_key, () => { vault.set("unlocked"); onOpen(); }, "Continue"));
      } catch (e) {
        err.textContent = e.message;
        form.removeAttribute("aria-busy");
        submit.disabled = false; relabel(submit, "vault", "Create vault");
      }
    } },
      h("div", { class: "field" }, h("label", { for: `vault-pass-${n}` }, "Choose a vault passphrase"), pass,
        h("div", { class: "hint" }, "At least 12 characters. It encrypts your notes and files on the Sidecar.")),
      h("div", { class: "field" }, h("label", { for: `vault-pass2-${n}` }, "Type it again"), again),
      err, h("div", { class: "row" }, submit));
    card.replaceChildren(
      h("h2", {}, icon("vault"), "Set up your vault"),
      h("p", { class: "muted" }, "Notes and other app data are stored encrypted. Pick a passphrase to create the vault. You'll get a recovery key next."),
      form);
    setTimeout(() => pass.focus(), 0);
  }

  function unlockForm() {
    const name = vault.secretName();
    const err = h("div", { class: "error-text", role: "alert" });
    const pass = h("input", { type: "password", id: `vault-pass-${n}`, autocomplete: "current-password", required: true });
    const submit = h("button", { type: "submit" }, icon("lock-open"), "Unlock");
    const form = h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      submit.disabled = true; relabel(submit, "lock-open", "Unlocking…");
      try {
        await api("POST", "/api/vault/unlock", { passphrase: pass.value });
        pass.value = "";
        vault.set("unlocked");
        onOpen();
      } catch (e) {
        err.textContent = e.status === 403 ? `That ${name} didn't unlock the vault.` : e.message;
        submit.disabled = false; relabel(submit, "lock-open", "Unlock");
        pass.select();
      }
    } },
      h("div", { class: "field" }, h("label", { for: `vault-pass-${n}` }, name.charAt(0).toUpperCase() + name.slice(1)), pass,
        vault.mode === "account" ? h("div", { class: "hint" }, "The password you sign in to Sidecar with.") : null),
      err,
      h("div", { class: "row" }, submit,
        vault.hasRecoveryKey ? h("button", { type: "button", class: "link", onclick: recoverForm }, "Forgot it? Use your recovery key") : null));
    card.replaceChildren(
      h("h2", {}, icon("lock"), "Vault locked"),
      h("p", { class: "muted" }, `Notes and files are encrypted. Unlock the vault to open them. It locks again after ${vault.idleMinutes} minutes without use.`),
      form);
    setTimeout(() => pass.focus(), 0);
  }

  function recoverForm() {
    const account = vault.mode === "account";
    const what = account ? "password" : "passphrase";
    const err = h("div", { class: "error-text", role: "alert" });
    const key = h("input", { type: "text", id: `rk-${n}`, autocomplete: "off", autocapitalize: "characters", spellcheck: "false", class: "mono", placeholder: "XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX", required: true });
    const pass = h("input", { type: "password", id: `rk-pass-${n}`, autocomplete: "new-password", required: true });
    const again = h("input", { type: "password", id: `rk-pass2-${n}`, autocomplete: "new-password", required: true });
    const submit = h("button", { type: "submit" }, icon("key-round"), "Open vault");
    const form = h("form", { onsubmit: async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (key.value.replace(/[\s-]/g, "").length !== 32) { err.textContent = "A recovery key has 32 letters and digits, in 8 groups of 4."; key.focus(); return; }
      if (!minLength(pass, err, what)) return;
      if (pass.value !== again.value) { err.textContent = `The two ${what}s don't match.`; again.focus(); return; }
      submit.disabled = true; relabel(submit, "key-round", "Opening…");
      try {
        await api("POST", "/api/vault/recover", { recovery_key: key.value, new_passphrase: pass.value });
        key.value = pass.value = again.value = "";
        vault.set("unlocked");
        toast(account ? "Vault opened. It now uses your current password." : "Vault opened with its new passphrase.");
        onOpen();
      } catch (e) {
        err.textContent = e.message;
        submit.disabled = false; relabel(submit, "key-round", "Open vault");
      }
    } },
      h("div", { class: "field" }, h("label", { for: `rk-${n}` }, "Recovery key"), key,
        h("div", { class: "hint" }, "Capitals and dashes are optional.")),
      h("div", { class: "field" }, h("label", { for: `rk-pass-${n}` }, account ? "Your current account password" : "New vault passphrase"), pass,
        h("div", { class: "hint" }, account
          ? "The password you sign in with now. From here on it unlocks the vault too."
          : "At least 12 characters. It replaces the old passphrase.")),
      h("div", { class: "field" }, h("label", { for: `rk-pass2-${n}` }, "Type it again"), again),
      err,
      h("div", { class: "row" }, submit, h("button", { type: "button", class: "link", onclick: unlockForm }, "Back")));
    card.replaceChildren(
      h("h2", {}, icon("key-round"), "Use your recovery key"),
      h("p", { class: "muted" }, "Use this if you forgot your " + vault.secretName() + " or the Sidecar was reset. Your recovery key stays the same."),
      form);
    setTimeout(() => key.focus(), 0);
  }
}

let dialog = null;

/** Opens the unlock (or set-up) form over whatever page is showing. */
export async function openVaultDialog() {
  if (dialog) return;
  // The page is making the vault or showing its new recovery key, which must not be redrawn.
  const making = $('#main .recovery, #main .gate form[aria-busy="true"]');
  if (making) { making.scrollIntoView({ block: "center" }); return; }
  const opener = document.activeElement;
  const el = dialog = h("dialog", { class: "sc-dialog vault-dialog" });
  // The form differs by how the vault was set up, and it may have been unlocked in another tab.
  try { await vault.refresh(); } catch (e) { dialog = null; toast(e.message); return; }
  if (dialog !== el) return; // the Sidecar went away meanwhile
  if (vault.state === "unlocked") { dialog = null; return; }
  el.setAttribute("aria-label", vault.state === "locked" ? "Unlock the vault" : "Set up your vault");
  // A new recovery key is shown only once, so nothing but its own button closes the dialog.
  const mustStay = () => !!el.querySelector('.recovery, form[aria-busy="true"]');
  let done = false;
  el.append(
    h("button", { type: "button", class: "sc-btn sc-btn--icon vault-dialog-close", title: "Close", "aria-label": "Close",
      onclick: () => { if (!mustStay()) el.close(); } }, icon("x")),
    vaultGate(() => { done = true; el.close(); }, { bare: true }));
  el.addEventListener("cancel", (ev) => { if (mustStay()) ev.preventDefault(); });
  el.addEventListener("close", () => {
    if (dialog !== el) return;
    if (!done && mustStay()) { el.showModal(); return; } // some browsers close on a second Escape anyway
    dialog = null;
    el.remove();
    // The button that opened it is often gone once the vault is open.
    if (done && !(opener && opener.isConnected && opener.offsetParent)) $("#main").focus({ preventScroll: true });
  });
  document.body.append(el);
  el.showModal();
}

/** Takes the dialog away at once, with anything typed in it: the Sidecar has stopped answering. */
export function dropVaultDialog() {
  const el = dialog;
  dialog = null;
  if (el) el.remove();
}

/** A button that opens the dialog, or null while the vault is open or its state isn't known. */
export function unlockButton(cls) {
  if (!vault.state || vault.state === "unlocked") return null;
  const locked = vault.state === "locked";
  return h("button", { type: "button", class: cls, "aria-haspopup": "dialog", "aria-label": locked ? "Unlock vault" : "Set up vault", onclick: openVaultDialog },
    icon(locked ? "lock-open" : "vault"), locked ? "Unlock" : "Set up");
}

export async function lockVault() {
  try {
    await api("POST", "/api/vault/lock");
    vault.set("locked");
    toast("Vault locked.");
  } catch (e) { toast(e.message); }
}
