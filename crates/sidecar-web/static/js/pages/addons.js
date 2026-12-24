// The Add-ons page (install, from a file too, settings, remove) and the page that shows one.

import { addons, hideFrames, isInstalled, showFrame } from "../addons.js";
import { $, api, errorBox, h, icon, skeleton, toast } from "../core.js";
import { fact } from "../ui.js";
import { vault, vaultGate } from "../vault.js";

const STATE = {
  available: ["Not installed", ""], installing: ["Installing…", "info"], stopped: ["Waiting for the vault", "warn"],
  starting: ["Starting…", "info"], running: ["Running", "ok"], failed: ["Not running", "bad"],
};
const NETWORK = {
  none: "None. It can't reach the internet, your home network or the rest of the Sidecar.",
  internet: "The internet only, not your home network or the rest of the Sidecar.",
  home: "The internet and your home network, not the rest of the Sidecar.",
};

const filesLink = (a, folder) => `#/files/${a.id}/${encodeURIComponent(folder)}`;

const addLabel = (a, folder) => (a.folders.length > 1 ? `Add to ${folder}` : "Add files");

function badge(a) {
  const [text, kind] = STATE[a.state];
  return h("span", { class: `sc-badge ${kind ? `sc-badge--${kind}` : ""}` }, text);
}

const notReviewed = () => h("span", { class: "sc-badge sc-badge--warn" }, "Not reviewed");

/** Runs a change, then shows the new state. */
async function change(button, fn) {
  button.disabled = true;
  try { await fn(); } catch (e) { toast(e.message); }
  button.disabled = false;
  await addons.refresh();
}

function facts(a) {
  return h("dl", { class: "facts" },
    fact("globe", "Network", NETWORK[a.network]),
    fact("lock", "Your data", ["Encrypted with your vault. It sees only what you put in ",
      a.folders.length ? a.folders.map((f, i) => [i ? ", " : "", isInstalled(a) ? h("a", { href: filesLink(a, f) }, `its ${f} folder`) : `its ${f} folder`]).flat() : "it", "."]),
    a.locks_with_vault ? fact("lock-keyhole", "Vault lock", "Always stops and closes when the vault locks. This can't be turned off.") : null,
    fact("memory-stick", "Memory", `Up to ${a.memory_mb} MB${addons.memoryLimits ? "" : " (not enforced on this Sidecar)"}`),
    a.state === "available" ? fact("download", "Download", `${a.download_mb} MB, needs internet once`) : null,
    fact("tag", "Version", [a.version, a.website ? [" · ", h("a", { href: a.website, target: "_blank", rel: "noopener noreferrer" }, "Website")] : null]),
    a.from_file ? fact("package", "Program", h("code", { title: a.image }, a.image.split("@")[0])) : null);
}

function options(a) {
  const fields = a.settings.map((s) => {
    const id = `set-${a.id}-${s.key}`;
    const sel = h("select", { id, onchange: () => change(sel, async () => {
      await api("PUT", `/api/addons/${a.id}/options`, { settings: { [s.key]: sel.value } });
      toast(`Saved. ${a.name} restarts with it.`);
    }) }, s.choices.map((c) => h("option", { value: c.value, selected: c.value === s.value }, c.label)));
    return h("div", { class: "field" }, h("label", { for: id }, s.label), sel);
  });
  if (a.locks_with_vault) return fields.length ? h("div", { class: "addon-options" }, fields) : null;
  const id = `keep-${a.id}`;
  const keep = h("input", { type: "checkbox", role: "switch", class: "sc-switch", id, checked: a.keep_running,
    onchange: () => change(keep, () => api("PUT", `/api/addons/${a.id}/options`, { keep_running: keep.checked })) });
  return h("div", { class: "addon-options" }, fields,
    h("div", { class: "field toggle" }, h("label", { class: "inline", for: id }, keep, icon("activity"), "Keep running when the vault locks"),
      h("div", { class: "hint" }, `Off: ${a.name} stops and its data closes with the vault, after ${vault.idleMinutes} minutes without use. On: it stays open until the Sidecar turns off, even unplugged on a battery.`)));
}

/** "Remove" opens the choice of what to do with the data. */
function removal(a, redraw) {
  const box = h("div", { class: "sc-callout sc-callout--gray addon-remove", role: "group", "aria-label": `Remove ${a.name}` });
  const go = (data, done) => (ev) => change(ev.currentTarget, async () => {
    await api("DELETE", `/api/addons/${a.id}${data ? "?data=1" : ""}`);
    removing.delete(a.id);
    toast(done);
  });
  const removed = a.state === "available"; // only its data is left
  const what = a.folders.length ? `everything in its ${a.folders.join(" and ")} folder` : "everything it stored";
  box.append(h("div", {},
    h("p", {}, removed ? `Erase ${a.name}'s data? That includes ${what}, for good.`
      : `Remove ${a.name}? Its data can stay on the Sidecar, encrypted, for if you install it again. Erasing it also erases ${what}, for good.`),
    h("div", { class: "row" },
      removed ? null : h("button", { type: "button", class: "ghost", onclick: go(false, `${a.name} removed. Its data is still here.`) }, "Remove, keep data"),
      h("button", { type: "button", class: "danger", onclick: go(true, `${a.name} and its data are gone.`) }, icon("trash-2"), removed ? "Erase data" : "Remove and erase data"),
      h("button", { type: "button", class: "ghost", onclick: () => { removing.delete(a.id); redraw(); } }, "Cancel"))));
  return box;
}
const removing = new Set();

function card(a, redraw) {
  const locked = vault.state !== "unlocked";
  const install = () => h("button", { type: "button", disabled: locked, onclick: (ev) => change(ev.currentTarget, () => api("POST", `/api/addons/${a.id}/install`)) },
    icon("download"), a.state === "failed" ? "Try again" : "Install");
  const inUse = a.state === "running" || a.state === "starting" || a.state === "stopped" || a.state === "failed";
  return h("section", { class: "card", "aria-labelledby": `addon-${a.id}` },
    h("div", { class: "card-head" }, h("h2", { id: `addon-${a.id}` }, icon(a.icon), a.name), h("div", { class: "row" }, a.from_file ? notReviewed() : null, badge(a))),
    h("p", { class: "muted" }, `${a.summary}.`),
    a.error ? h("div", { class: "sc-callout sc-callout--bad", role: "alert" }, icon("triangle-alert"), h("span", {}, a.error)) : null,
    a.has_kept_data && a.state === "available" ? h("p", { class: "muted" }, "Its data from before is still here and comes back when you install it.") : null,
    facts(a),
    inUse && !locked ? options(a) : null,
    removing.has(a.id) ? removal(a, redraw) : h("div", { class: "row addon-actions" },
      a.state === "running" ? h("a", { class: "button", href: `#/addon/${a.id}` }, icon(a.icon), `Open ${a.name}`) : null,
      a.state === "available" || a.state === "failed" ? install() : null,
      a.state === "running" ? a.folders.map((f) => h("a", { class: "button ghost", href: filesLink(a, f) }, icon("folder"), addLabel(a, f))) : null,
      inUse || a.has_kept_data ? h("button", { type: "button", class: "danger", disabled: locked, onclick: () => { removing.add(a.id); redraw(); } }, icon("trash-2"), a.state === "available" ? "Erase its data…" : "Remove…")
        // From a file, and neither installed nor with data: nothing to ask about.
        : a.from_file && a.state === "available" ? h("button", { type: "button", class: "danger", disabled: locked, onclick: (ev) => change(ev.currentTarget, () => api("DELETE", `/api/addons/${a.id}`)) }, icon("trash-2"), "Remove") : null));
}

const MAX_FILE = 16 * 1024; // the server's limit too

const REACH = {
  none: "",
  internet: " It can also send that anywhere on the internet.",
  home: " It can also send that anywhere on the internet, and reach the devices on your home network.",
};

/** What the add-on in a file asks for, and the button that installs it. */
function review(file, { addon: a, before }, close) {
  const problem = h("div", { role: "alert" });
  const go = h("button", { type: "button", onclick: async () => {
    go.disabled = true;
    problem.replaceChildren();
    try {
      await api("POST", "/api/addon-file/install", { file });
      close();
      await addons.refresh();
    } catch (e) {
      problem.replaceChildren(errorBox(e));
      go.disabled = false;
    }
  } }, icon("download"), before && before.state !== "available" ? `Update to ${a.version}` : `Install ${a.name}`);
  const heading = h("h2", { id: "addon-review", tabindex: "-1" }, icon(a.icon), a.name);
  const changes = before ? [
    before.state === "available" ? `${before.name} was here before, and its data still is: this add-on will be able to read it.`
      : `This replaces ${before.name} ${before.version}. It keeps the settings, and can read all the data ${before.name} has.`,
    before.network !== a.network ? " What it can reach on the network changes too; see below." : "",
  ].join("") : "";
  const el = h("section", { class: "card", "aria-labelledby": "addon-review" },
    h("div", { class: "card-head" }, heading, notReviewed()),
    h("p", { class: "muted" }, a.summary),
    h("div", { class: "sc-callout sc-callout--warn addon-note" }, icon("triangle-alert"),
      h("span", {}, `Nobody has checked this add-on for Sidecar. Install it only if you made it or trust whoever did. It can't open your notes, files or passwords, but it can do what it likes with anything you put in it.${REACH[a.network]}`)),
    changes ? h("div", { class: "sc-callout sc-callout--info addon-note" }, icon("info"), h("span", {}, changes)) : null,
    facts(a), problem,
    h("div", { class: "row addon-actions" }, go, h("button", { type: "button", class: "ghost", onclick: close }, "Cancel")));
  return { el, heading };
}

export function renderAddons(main) {
  const notes = h("div", {});
  // Outside the list, which redraws while something installs.
  const fromFile = h("div", { class: "addon-from-file" });
  const close = () => { fromFile.replaceChildren(); pick.focus(); };
  const input = h("input", { type: "file", accept: ".toml", hidden: true, onchange: async () => {
    const [f] = input.files;
    input.value = "";
    if (!f) return;
    pick.disabled = true;
    try {
      if (f.size > MAX_FILE) throw new Error("That file is too big to be an add-on. Add-on files are small text files, usually called addon.toml.");
      const text = await f.text();
      const { el, heading } = review(text, await api("POST", "/api/addon-file/review", { file: text }), close);
      fromFile.replaceChildren(el);
      heading.focus();
    } catch (e) {
      fromFile.replaceChildren(h("div", { class: "sc-callout sc-callout--bad", role: "alert" }, icon("triangle-alert"),
        h("span", {}, h("strong", {}, f.name), `: ${e.message}`)));
    }
    pick.disabled = vault.state !== "unlocked";
  } });
  const pick = h("button", { type: "button", class: "ghost", onclick: () => input.click() }, icon("upload"), "Install from a file");
  const box = h("div", { class: "sections" }, h("section", { class: "card" }, skeleton(4)));
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, icon("blocks", "sc-icon--md"), "Add-ons"),
      h("p", { class: "muted" }, "Optional apps that run on your Sidecar, each shut off from your notes, files and passwords.")), pick, input),
    notes, fromFile, box));

  let shown = "";
  function draw() {
    pick.disabled = vault.state !== "unlocked" || !addons.available;
    if (vault.state !== "unlocked") fromFile.replaceChildren();
    if (addons.available === null) return;
    // Redraw only on a change, so an open menu or the keyboard's place survives.
    const now = JSON.stringify([addons.list, addons.available, addons.memoryLimits, vault.state, [...removing]]);
    if (now === shown) return;
    shown = now;
    notes.replaceChildren(...(vault.state === "unlocked" ? [] : [h("div", { class: "sc-callout sc-callout--info addon-note" }, icon("lock"),
      h("span", {}, "Unlock the vault to install or change add-ons. ", h("a", { href: "#/files" }, "Unlock")))]));
    box.replaceChildren(...(addons.available
      ? addons.list.map((a) => card(a, draw))
      : [h("section", { class: "card" }, errorBox(new Error(addons.error)))]));
  }
  addons.listeners.add(draw);
  vault.listeners.add(draw);
  vault.refresh().catch(() => {}).then(() => addons.refresh());
  return () => { addons.listeners.delete(draw); vault.listeners.delete(draw); };
}

/** One add-on's page: its frame once it runs, or why it isn't there yet. */
export function renderAddon(main, id) {
  let shown = "", closed = false;
  const message = (...content) => {
    hideFrames();
    main.replaceChildren(h("div", { class: "page" }, h("div", { class: "gate" }, h("div", { class: "card", role: "status" }, content))));
  };
  const back = () => h("a", { class: "button ghost", href: "#/addons" }, icon("arrow-left"), "Go to Add-ons");

  async function draw() {
    if (closed || addons.available === null) return;
    const a = addons.get(id);
    const now = JSON.stringify([a, vault.state]);
    if (now === shown) return;
    shown = now;
    if (!a || a.state === "available") {
      return message(h("h1", {}, a ? `${a.name} isn't installed` : "That add-on isn't here"), h("div", { class: "row" }, back()));
    }
    document.title = `${a.name} · Sidecar`;
    if (a.state === "running" && (vault.state === "unlocked" || a.keep_running)) return open(a);
    if (vault.state !== "unlocked") {
      hideFrames();
      return main.replaceChildren(h("div", { class: "page" }, vaultGate(() => {})));
    }
    if (a.state === "failed") return message(h("h1", {}, `${a.name} isn't running`), h("p", {}, a.error), h("div", { class: "row" }, back()));
    message(h("h1", {}, a.state === "installing" ? `Installing ${a.name}…` : `Starting ${a.name}…`),
      h("p", { class: "muted" }, "This page opens it by itself when it's ready."), skeleton(2));
  }

  async function open(a) {
    if (!a.url) return message(h("h1", {}, `${a.name} has no address`), h("p", { class: "muted" }, "Add-on pages need Sidecar's front door, which isn't part of this setup."));
    // A frame can't show the browser's certificate warning; it just stays empty. Ask first.
    try { await fetch(new URL(".well-known/sidecar-ping", a.url), { mode: "no-cors", credentials: "include", cache: "no-store" }); }
    catch {
      if (closed) return;
      return message(h("h1", {}, `Let ${a.name} open here`),
        h("p", {}, `${a.name} has an address of its own, and this browser doesn't trust its certificate yet. Open it once in a tab, accept the warning as you did for Sidecar, then come back.`),
        h("div", { class: "row" },
          h("a", { class: "button", href: a.url, target: "_blank", rel: "noopener noreferrer" }, icon("external-link"), `Open ${a.name} in a tab`),
          h("button", { type: "button", class: "ghost", onclick: () => { shown = ""; draw(); } }, "Try again")));
    }
    if (closed) return;
    main.replaceChildren(h("div", { class: "addon-bar" },
      h("h1", {}, icon(a.icon), a.name),
      h("div", { class: "row" }, a.from_file ? notReviewed() : null,
        a.folders.map((f) => h("a", { class: "button ghost small", href: filesLink(a, f) }, icon("folder"), addLabel(a, f))),
        // The dashboard closes its own frame when the vault locks, but not another tab.
        a.locks_with_vault ? null : h("a", { class: "button ghost small", href: a.url, target: "_blank", rel: "noopener noreferrer" }, icon("external-link"), "Open in a tab"))));
    showFrame(a);
  }

  addons.listeners.add(draw);
  vault.listeners.add(draw);
  main.append(h("div", { class: "page" }, skeleton(3)));
  vault.refresh().catch(() => {}).then(() => addons.refresh());
  return () => { closed = true; addons.listeners.delete(draw); vault.listeners.delete(draw); hideFrames(); };
}
