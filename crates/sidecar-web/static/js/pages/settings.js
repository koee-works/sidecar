// Settings page: appearance, vault, updates, power, phone rescue and account.

import { $, api, errorBox, h, icon, relabel, skeleton, toast } from "../core.js";
import { lockVault, recoveryKeyPanel, vault } from "../vault.js";
import { theme } from "../prefs.js";
import { fact, fold, sections, subgrid } from "../ui.js";
import { rescueCard } from "../rescue.js";
import { powerCard } from "../power.js";
import { updateCard } from "../update.js";

function appearanceCard() {
  const box = h("div", {}, skeleton(2));
  const card = h("section", { class: "card appearance", "aria-labelledby": "ap-title" },
    h("div", { class: "card-head" }, h("h2", { id: "ap-title" }, icon("palette"), "Appearance")), box);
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
    const densities = [["dense", "Dense", "rows-4"], ["standard", "Standard", "rows-3"], ["comfy", "Comfy", "rows-2"]];
    box.replaceChildren(subgrid([
      h("div", { class: "field" }, h("div", { class: "label", id: "mode-label" }, "Mode"),
        h("div", { class: "segmented", role: "group", "aria-labelledby": "mode-label" },
          modes.map(([id, label, ic]) => h("button", {
            type: "button", "aria-pressed": String(cur.mode === id),
            onclick: () => pick({ ...cur, mode: id }),
          }, icon(ic), label)))),
      h("div", { class: "field" }, h("div", { class: "label", id: "density-label" }, "Density"),
        h("div", { class: "segmented", role: "group", "aria-labelledby": "density-label" },
          densities.map(([id, label, ic]) => h("button", {
            type: "button", "aria-pressed": String((cur.density || "standard") === id),
            onclick: () => pick({ ...cur, density: id }),
          }, icon(ic), label))),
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

export function renderSettings(main) {
  const pCard = powerCard();
  const rCard = rescueCard();
  const uCard = updateCard();
  const vaultBox = h("div", {}, skeleton(2));
  const account = h("div", {}, skeleton(2));
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, icon("settings", "sc-icon--md"), "Settings"))),
    sections(
      h("section", { class: "card", "aria-labelledby": "v-title" },
        h("div", { class: "card-head" }, h("h2", { id: "v-title" }, icon("vault"), "Vault")), vaultBox),
      h("section", { class: "card", "aria-labelledby": "a-title" },
        h("div", { class: "card-head" }, h("h2", { id: "a-title" }, icon("user"), "Account")), account),
      appearanceCard(), uCard, pCard, rCard)));

  const drawVault = () => {
    const st = vault.state;
    const label = st === "unlocked" ? ["Unlocked", "ok"] : st === "locked" ? ["Locked", "warn"] : ["Not set up", "warn"];
    vaultBox.replaceChildren(
      h("dl", { class: "facts" },
        fact(st === "unlocked" ? "lock-open" : "lock", "State", label[0], label[1]),
        fact("timer", "Locks after", `${vault.idleMinutes} minutes without use`),
        st === "uninitialized" ? null : [
          fact("fingerprint-pattern", "Unlocks with", vault.mode === "account" ? "Your account password" : "A separate vault passphrase"),
          fact("key-round", "Recovery key", vault.hasRecoveryKey ? "Made" : "None yet", vault.hasRecoveryKey ? "ok" : "warn")]),
      h("div", { class: "row vault-actions" },
        st === "unlocked" ? h("button", { type: "button", class: "ghost", onclick: lockVault }, icon("lock"), "Lock now") :
          h("a", { class: "button ghost", href: "#/notes" }, icon(st === "locked" ? "lock-open" : "vault"), st === "locked" ? "Unlock" : "Set up"),
        st === "unlocked" ? newKeyButton() : null),
      fold("vault-crypto", "shield-check", "How your notes are protected",
        h("dl", { class: "facts" },
          fact("lock-keyhole", "Encryption", "XChaCha20-Poly1305"),
          fact("key-round", "Key", "Made from your password or passphrase with Argon2id. Kept only in memory while unlocked."))));
  };
  // Two clicks, because the old key stops working.
  const newKeyButton = () => {
    let armed = false;
    const b = h("button", { type: "button", class: "ghost", onclick: async () => {
      if (!armed) {
        armed = true;
        relabel(b, "triangle-alert", vault.hasRecoveryKey ? "Old key stops working. Click again" : "Click again to make it");
        return;
      }
      b.disabled = true;
      try {
        const r = await api("POST", "/api/vault/recovery-key");
        vault.hasRecoveryKey = true;
        vaultBox.replaceChildren(recoveryKeyPanel(r.recovery_key, drawVault, "Done"));
      } catch (e) { toast(e.message); b.disabled = false; }
    } }, icon("key-round"), vault.hasRecoveryKey ? "Make a new recovery key" : "Make a recovery key");
    return b;
  };
  vault.refresh().then(drawVault).catch((e) => vaultBox.replaceChildren(errorBox(e)));
  vault.listeners.add(drawVault);

  api("GET", "/api/me").then((me) => {
    account.replaceChildren(
      h("dl", { class: "facts" }, fact("circle-user", "Signed in as", me.name || me.user || "Unknown")),
      ...(me.logout_url ? [h("div", { class: "row" }, h("a", { class: "button ghost", href: me.logout_url }, icon("log-out"), "Sign out"))] : []));
    if (account.lastChild && me.logout_url) account.lastChild.style.marginTop = "var(--sc-space-4)";
  }).catch((e) => account.replaceChildren(errorBox(e)));

  return () => { vault.listeners.delete(drawVault); pCard.dispose(); rCard.dispose(); uCard.dispose(); };
}
