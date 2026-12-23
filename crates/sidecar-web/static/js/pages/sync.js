// The Sync page: turning sync on, connections and how they're doing, adding one, settings.

import { api, errorBox, h, icon, skeleton, timeAgo, toast } from "../core.js";
import { KINDS, sync } from "../sync.js";
import { fact, fold, sections } from "../ui.js";
import { vault, vaultGate } from "../vault.js";

const STATE = {
  idle: ["Up to date", "ok", "circle-check"], syncing: ["Syncing…", "info", "refresh-cw"], offline: ["Can't reach it", "warn", "cloud-off"],
  held: ["Needs your answer", "warn", "triangle-alert"], unsure: ["Needs your answer", "warn", "triangle-alert"], failed: ["Not syncing", "bad", "circle-x"],
};
const EVERY = [[5, "Every 5 minutes"], [15, "Every 15 minutes"], [60, "Every hour"], [360, "Every 6 hours"], [0, "Only when I press Sync now"]];

export const syncedLink = (name) => `#/files/sync/${encodeURIComponent(name)}`;
const callout = (kind, iconName, ...content) => h("div", { class: `sc-callout sc-callout--${kind}`, role: kind === "bad" ? "alert" : undefined }, icon(iconName), h("div", {}, content));
const external = (href, text) => h("a", { href, target: "_blank", rel: "noopener noreferrer" }, text);

function fmtBytes(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1000 && i < units.length - 1) { n /= 1000; i++; }
  return `${n < 10 && i ? n.toFixed(1) : Math.round(n)} ${units[i]}`;
}

/** Runs a button's request, showing what went wrong. */
async function run(button, fn) {
  button.disabled = true;
  try { await fn(); } catch (e) { toast(e.message); }
  button.disabled = false;
}

const button = (iconName, text, fn, cls = "ghost") =>
  h("button", { type: "button", class: cls, onclick: (ev) => run(ev.currentTarget, fn) }, icon(iconName), text);

/** Text to copy, such as a key, with a button for it. */
function copyable(text, label) {
  return h("div", { class: "sync-copy" }, h("code", {}, text),
    h("button", { type: "button", class: "ghost small", onclick: async () => {
      try { await navigator.clipboard.writeText(text); toast(`${label} copied.`); }
      catch { toast("This browser didn't allow copying. Select the text instead."); }
    } }, icon("copy"), "Copy"));
}

// ---- sync is off

function offCard(s) {
  const e = s.engine;
  if (e.state === "downloading") {
    return h("section", { class: "card", role: "status" }, h("h2", {}, icon("download"), "Getting ready…"),
      h("p", { class: "muted" }, "Sidecar is downloading the sync program, about 32 MB. This page goes on by itself."), skeleton(2));
  }
  return h("section", { class: "card" }, h("h2", {}, icon("folder-sync"), "Sync is off"),
    h("p", { class: "muted" }, "Turn it on to get a Synced folder on the Files page. What you put in it is kept the same on your home server or in your cloud. Nothing else leaves the Sidecar."),
    e.error ? callout("bad", "circle-x", e.error) : null,
    s.problem ? callout("bad", "circle-x", s.problem) : null,
    h("dl", { class: "facts" },
      fact("arrow-right-left", "Works both ways", "Changes, new files and deletions on either side reach the other."),
      fact("lock", "On the Sidecar", "Encrypted with your vault. It closes when the vault locks."),
      fact("shield-check", "At the other end", "Readable there, or encrypted if you choose so for a connection."),
      fact("download", "Download", ["32 MB, needs internet once: ", external("https://rclone.org", "rclone"), ", a free sync program"])),
    h("div", { class: "row addon-actions" }, button("power", e.error ? "Try again" : "Turn on sync", () => sync.ask("turn_on"), "")));
}

// ---- one connection

const removing = new Set();
const keys = new Map(); // id -> encryption key, once shown

function needsAnswer(c) {
  if (c.state === "held") {
    return callout("warn", "triangle-alert", h("p", {}, c.message, " Sidecar stopped to make sure that's right."),
      h("div", { class: "row" },
        button("rotate-ccw", "Bring the files back", () => sync.ask("start_over", { id: c.id }), "small"),
        button("trash-2", "Delete them on both sides", () => sync.ask("sync_now", { id: c.id, allow_deletions: true }), "danger small")));
  }
  return callout("warn", "triangle-alert", h("p", {}, c.message, " Comparing both sides again deletes nothing. Where a file differs, the newer one stays, and files deleted on only one side come back."),
    h("div", { class: "row" }, button("refresh-cw", "Compare both sides again", () => sync.ask("start_over", { id: c.id }), "small")));
}

function conflicts(c) {
  const n = c.conflict_count;
  if (!n) return null;
  const more = n - c.conflicts.length;
  return fold(`conflicts-${c.id}`, "copy", `${n} file${n === 1 ? "" : "s"} changed on both sides`,
    h("p", { class: "muted" }, "Both versions were kept. The newer one has the usual name, and the other one is beside it with “conflict” in its name. Compare them on the Files page and delete the one you don't need."),
    h("ul", { class: "list" }, c.conflicts.map((p) => h("li", {}, h("span", { class: "name", title: p }, icon("file"), p)))),
    more > 0 ? h("p", { class: "muted" }, `And ${more} more.`) : null);
}

function removal(c, redraw) {
  const go = (erase) => () => sync.ask("disconnect", { id: c.id, delete_files: erase }).then(() => {
    removing.delete(c.id);
    toast(erase ? `${c.name} removed, and its files erased from the Sidecar.` : `${c.name} removed. Its files are still in Synced.`);
  });
  return h("div", { class: "sc-callout sc-callout--gray addon-remove", role: "group", "aria-label": `Remove ${c.name}` }, h("div", {},
    h("p", {}, `Stop syncing ${c.name}? Nothing changes at the other end. The files here can stay on the Sidecar, encrypted, or be erased from it.${c.encrypted ? " Save its encryption key first: without it, nobody can read the files at the other end." : ""}`),
    h("div", { class: "row" },
      button("unplug", "Remove, keep files here", go(false)),
      button("trash-2", "Remove and erase files here", go(true), "danger"),
      h("button", { type: "button", class: "ghost", onclick: () => { removing.delete(c.id); redraw(); } }, "Cancel"))));
}

function connectionCard(c, redraw) {
  const kind = KINDS[c.kind];
  const [text, tone, stateIcon] = STATE[c.state];
  const share = c.total_bytes ? Math.min(1, c.done_bytes / c.total_bytes) : 0;
  const bar = h("div", { class: "sc-progress", role: "progressbar", "aria-label": `Syncing ${c.name}`, "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(Math.round(share * 100)) }, h("span"));
  bar.firstChild.style.width = `${share * 100}%`;
  const ask = c.state === "held" || c.state === "unsure";
  return h("section", { class: "card", "aria-labelledby": `sync-${c.id}` },
    h("div", { class: "card-head" }, h("h2", { id: `sync-${c.id}` }, icon(kind.icon), c.name),
      h("span", { class: `sc-badge sc-badge--${tone}` }, icon(stateIcon), text)),
    ask ? needsAnswer(c) : c.message ? callout(c.state === "offline" ? "warn" : "bad", stateIcon, c.message, c.state === "offline" ? " Sidecar tries again by itself." : "") : null,
    c.state === "syncing" && c.total_bytes ? h("div", { class: "sync-progress" }, bar, h("span", { class: "meta" }, `${fmtBytes(c.done_bytes)} of ${fmtBytes(c.total_bytes)}`)) : null,
    h("dl", { class: "facts" },
      fact("route", "Syncs with", [c.place.startsWith(kind.label) ? null : `${kind.label} · `, h("span", { class: "sync-place" }, c.place)]),
      fact("clock", "Last synced", c.last_ok ? timeAgo(c.last_ok * 1000) : "Not yet"),
      fact("files", "Files", c.files.toLocaleString()),
      fact(c.encrypted ? "lock" : "lock-open", "At the other end", c.encrypted ? "Encrypted, names too" : "Readable")),
    keys.has(c.id) ? callout("info", "key-round", h("p", {}, "Save this key somewhere safe, such as a password manager. Without it, nobody can read the files at the other end, not even you."), copyable(keys.get(c.id), "Key")) : null,
    conflicts(c),
    removing.has(c.id) ? removal(c, redraw) : h("div", { class: "row addon-actions" },
      h("button", { type: "button", disabled: c.state === "syncing" || ask, onclick: (ev) => run(ev.currentTarget, () => sync.ask("sync_now", { id: c.id })) }, icon("refresh-cw"), "Sync now"),
      h("a", { class: "button ghost", href: syncedLink(c.name) }, icon("folder-open"), "Open folder"),
      c.encrypted && !keys.has(c.id) ? button("key-round", "Show key", () => showKey(c.id).then(redraw)) : null,
      h("button", { type: "button", class: "danger", onclick: () => { removing.add(c.id); redraw(); } }, icon("trash-2"), "Remove…")));
}

async function showKey(id) { keys.set(id, (await api("POST", "/api/sync", { do: "show_key", id })).key); }

// ---- the rest of the page

function emptyCard() {
  return h("section", { class: "card" }, h("h2", {}, icon("folder-sync"), "Nothing syncs yet"),
    h("p", { class: "muted" }, "Add your home server or a cloud. Each connection gets its own folder inside Synced, so what's meant for one place doesn't go to another."),
    h("div", { class: "row" }, h("a", { class: "button", href: "#/sync/add" }, icon("plus"), "Add a connection")));
}

function leftoverCard(names) {
  return h("section", { class: "card" }, h("h2", {}, icon("folder"), "Folders that no longer sync"),
    h("p", { class: "muted" }, "Their connection was removed. To sync one again, add a connection with the same name."),
    h("ul", { class: "list" }, names.map((n) => h("li", {}, h("span", { class: "name" }, icon("folder"), n),
      h("div", { class: "row" }, h("a", { class: "button ghost small", href: syncedLink(n) }, icon("folder-open"), "Open"), eraseButton(n))))));
}

/** Two clicks: the first arms the button, as on the Files page. */
function eraseButton(name) {
  const b = h("button", { type: "button", class: "danger small", onclick: () => {
    if (b.dataset.armed !== "1") {
      b.dataset.armed = "1";
      b.replaceChildren(icon("trash-2"), "Erase for good?");
      setTimeout(() => { if (b.isConnected) { b.dataset.armed = ""; b.replaceChildren(icon("trash-2"), "Erase"); } }, 4000);
      return;
    }
    run(b, () => sync.ask("delete_leftover", { name }));
  } }, icon("trash-2"), "Erase");
  return b;
}

function settingsCard(s) {
  const every = h("select", { id: "sync-every", onchange: () => run(every, async () => {
    await sync.ask("set_options", { every_minutes: Number(every.value) });
    toast("Saved.");
  }) }, EVERY.map(([v, label]) => h("option", { value: String(v), selected: v === s.every_minutes }, label)));
  const keep = h("input", { type: "checkbox", role: "switch", class: "sc-switch", id: "sync-keep", checked: s.keep_running,
    onchange: () => run(keep, () => sync.ask("set_options", { keep_running: keep.checked })) });
  return h("section", { class: "card" }, h("h2", {}, icon("settings"), "Settings"),
    h("div", { class: "addon-options" },
      h("div", { class: "field" }, h("label", { for: "sync-every" }, "Sync by itself"), every,
        h("div", { class: "hint" }, s.metered ? "You're on a connection that counts data, such as a phone's. Until you leave it, Sidecar syncs only when you press Sync now." : "On a connection that counts data, such as a phone's, Sidecar waits for you to press Sync now.")),
      h("div", { class: "field toggle" }, h("label", { class: "inline", for: "sync-keep" }, keep, icon("activity"), "Keep syncing when the vault locks"),
        h("div", { class: "hint" }, `Off: syncing stops and the Synced folder closes with the vault, after ${vault.idleMinutes} minutes without use. On: it stays open until the Sidecar turns off.`))),
    s.public_key ? fold("sync-key", "key-round", "This Sidecar's SSH key",
      h("p", { class: "muted" }, "A server that has this line in ~/.ssh/authorized_keys lets the Sidecar in without a password."), copyable(s.public_key, "SSH key")) : null,
    s.connections.length || s.leftovers.length ? null : h("div", { class: "row addon-actions" }, button("power", "Turn off sync", () => sync.ask("turn_off"))));
}

export function renderSync(main, rest) {
  const [part, kind] = (rest || "").split("/");
  if (part === "add") return renderAdd(main, KINDS[kind] ? kind : null);
  const box = h("div", { class: "sections" }, h("section", { class: "card" }, skeleton(4)));
  const add = h("a", { class: "button", href: "#/sync/add", hidden: true }, icon("plus"), "Add a connection");
  main.append(h("div", { class: "page" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, icon("folder-sync", "sc-icon--md"), "Sync"),
      h("p", { class: "muted" }, "Keep files the same on your Sidecar and your home server or cloud.")), add), box));

  let shown = "";
  function draw(force) {
    const s = sync.status;
    if (vault.state !== "unlocked") { keys.clear(); removing.clear(); }
    // Redraw only on a change, so an open menu or the keyboard's place survives. Once a
    // minute anyway, for the "min ago"s.
    const now = JSON.stringify([s, sync.error && sync.error.message, vault.state, Math.floor(Date.now() / 60000)]);
    if (force !== true && (now === shown || (box.contains(document.activeElement) && document.activeElement.matches("select")))) return;
    shown = now;
    add.hidden = !(s && s.engine.state === "ready" && s.open && s.connections.length);
    if (vault.state && vault.state !== "unlocked") return box.replaceChildren(vaultGate(() => sync.refresh()));
    if (sync.error) return box.replaceChildren(h("section", { class: "card" }, errorBox(sync.error)));
    if (!s) return;
    if (s.engine.state !== "ready") return box.replaceChildren(offCard(s));
    if (!s.open) {
      return box.replaceChildren(h("section", { class: "card", role: "status" },
        s.problem ? callout("bad", "circle-x", s.problem) : [h("p", { class: "muted" }, "Opening the Synced folder…"), skeleton(2)]));
    }
    box.replaceChildren(...(s.connections.length ? s.connections.map((c) => connectionCard(c, () => draw(true))) : [emptyCard()]),
      ...(s.leftovers.length ? [leftoverCard(s.leftovers)] : []), settingsCard(s));
  }
  const stop = sync.watch(draw);
  vault.listeners.add(draw);
  vault.refresh().catch(() => {}).then(() => sync.refresh());
  return () => { stop(); vault.listeners.delete(draw); keys.clear(); removing.clear(); };
}

// ---- adding a connection

const ABOUT = {
  ssh: "Over SSH. Also right for a folder that Syncthing shares.",
  smb: "Synology, QNAP, TrueNAS, or a folder shared by Windows.",
  nextcloud: "On your own server or at a provider.",
  onedrive: "Sign in with your Microsoft account.",
  dropbox: "Sign in with your Dropbox account.",
  drive: "Takes about ten minutes to set up at Google first.",
  s3: "Amazon S3, Backblaze B2, Wasabi, MinIO and others.",
};

function renderAdd(main, kind) {
  const box = h("div", { class: "sections" });
  const back = h("a", { class: "button ghost", href: kind ? "#/sync/add" : "#/sync" }, icon("arrow-left"), "Back");
  main.append(h("div", { class: "page" }, h("div", { class: "page-head" },
    h("div", {}, h("h1", {}, icon(kind ? KINDS[kind].icon : "plus", "sc-icon--md"), kind ? `Connect ${/^[A-Z][a-z]+ (share|server|storage)/.test(KINDS[kind].label) ? `a ${KINDS[kind].label}` : KINDS[kind].label}` : "Add a connection"),
      h("p", { class: "muted" }, kind ? ABOUT[kind] : "Where should the files in this folder also be?")), back), box));
  let drawn = false, form = null;
  function draw() {
    if (!vault.state) return;
    if (vault.state !== "unlocked") { drawn = false; form = null; box.replaceChildren(vaultGate(() => sync.refresh())); return; }
    if (sync.error) { drawn = false; box.replaceChildren(h("section", { class: "card" }, errorBox(sync.error))); return; }
    if (!sync.status || drawn) return;
    if (!sync.on) { location.hash = "#/sync"; return; }
    drawn = true;
    if (!kind) return box.replaceChildren(...choices());
    form = connectForm(kind, sync.status);
    box.replaceChildren(form);
  }
  const stop = sync.watch(draw);
  vault.listeners.add(draw);
  vault.refresh().catch(() => {}).then(() => sync.refresh());
  return () => { stop(); vault.listeners.delete(draw); };
}

function choices() {
  const group = (title, iconName, cloud) => h("section", { class: "sync-kinds", "aria-label": title }, h("h2", {}, icon(iconName), title),
    h("div", { class: "tiles" }, Object.entries(KINDS).filter(([, k]) => !!k.cloud === cloud).map(([id, k]) =>
      h("a", { class: "tile", href: `#/sync/add/${id}` }, icon(k.icon, "sc-icon--md"), h("strong", {}, k.label), h("span", {}, ABOUT[id])))));
  return [group("At home", "house", false), group("Cloud storage", "cloud", true)];
}

let fieldId = 0;
/** A labelled field. `hint` may hold nodes. */
function field(label, input, hint) {
  input.id = input.id || `sync-f${++fieldId}`;
  const note = hint ? h("div", { class: "hint", id: `${input.id}-hint` }, hint) : null;
  if (note) input.setAttribute("aria-describedby", note.id);
  return h("div", { class: "field" }, h("label", { for: input.id }, label), input, note);
}
const text = (attrs = {}) => h("input", { type: "text", autocomplete: "off", autocapitalize: "none", spellcheck: "false", ...attrs });
const secret = (attrs = {}) => h("input", { type: "password", autocomplete: "new-password", required: true, ...attrs });

/** A name that no folder in Synced has yet. */
function freeName(want, s) {
  const taken = new Set(s.connections.map((c) => c.name.toLowerCase()));
  for (let n = 1; ; n++) { const name = n === 1 ? want : `${want} ${n}`; if (!taken.has(name.toLowerCase())) return name; }
}

function connectForm(kind, s) {
  const K = KINDS[kind];
  const name = text({ required: true, maxlength: "32", value: freeName(K.name, s), autocapitalize: "words" });
  const folder = text({ required: true, value: K.cloud && kind !== "s3" ? "Sidecar" : "" });
  const get = { name: () => name.value, folder: () => folder.value };
  const rows = [field("Name", name, "Also the name of its folder in Synced. Letters, digits, spaces and dashes.")];
  const more = [];
  const host = text({ required: true, inputmode: "url" });
  const user = text({ required: true });
  const password = secret();
  const port = h("input", { type: "number", min: "1", max: "65535", inputmode: "numeric" });

  if (kind === "ssh") {
    const how = h("select", { onchange: () => { pass.hidden = how.value !== "password"; password.required = !pass.hidden; key.hidden = !pass.hidden; } },
      h("option", { value: "password" }, "With a password"), h("option", { value: "key" }, "With this Sidecar's key"));
    const pass = field("Password", password, "Kept on the Sidecar, encrypted with your vault.");
    const key = h("div", { class: "field", hidden: true }, h("p", { class: "hint" }, "On the server, add this line to the file .ssh/authorized_keys in that user's home folder:"), copyable(s.public_key, "SSH key"));
    rows.push(field("Server address", host, "A name or number, such as home.lan or 192.168.1.20. Away from home, use its Tailscale or VPN address."),
      field("User name", user, "With Syncthing, the user it runs as, so that it may change the files."),
      field("Sign in", how), pass, key,
      field("Folder on the server", folder, "Such as Sync/Sidecar in that user's home folder, or /srv/files. If Syncthing shares it, the files reach your other devices too."));
    more.push(field("Port", port, "Only if it isn't 22."));
    Object.assign(get, { host: () => host.value, port: () => Number(port.value) || null, user: () => user.value, use_key: () => how.value === "key", password: () => (how.value === "key" ? "" : password.value) });
  } else if (kind === "smb") {
    rows.push(field("Address", host, "A name or number, such as nas.lan or 192.168.1.30."), field("User name", user),
      field("Password", password, "Kept on the Sidecar, encrypted with your vault."),
      field("Shared folder", folder, "The share's name, then a folder in it if you like, such as Documents/Sidecar."));
    more.push(field("Port", port, "Only if it isn't 445."));
    Object.assign(get, { host: () => host.value, port: () => Number(port.value) || null, user: () => user.value, password: () => password.value });
  } else if (kind === "nextcloud") {
    folder.value = "Sidecar";
    rows.push(field("Address", host, "As in your browser, such as https://cloud.example.com."), field("User name", user),
      field("App password", password, "In Nextcloud, make one under Personal settings, Security. Your normal password doesn't work if you use two-step sign-in."),
      field("Folder", folder, "Made if it isn't there yet."));
    Object.assign(get, { host: () => host.value, user: () => user.value, password: () => password.value });
  } else if (kind === "s3") {
    const region = text();
    host.required = false;
    rows.push(field("Endpoint", host, "Your provider's address for S3, such as https://s3.eu-central-003.backblazeb2.com. Leave it empty for Amazon."),
      field("Region", region, "Such as us-east-1. Needed for Amazon; many others don't need one."),
      field("Access key ID", user), field("Secret access key", password, "Make a key that may only use this one bucket. Kept on the Sidecar, encrypted with your vault."),
      field("Bucket and folder", folder, "The bucket must exist already. A folder in it is optional, such as my-bucket/sidecar."));
    Object.assign(get, { host: () => host.value, region: () => region.value, user: () => user.value, password: () => password.value });
  } else {
    const id = text({ required: kind === "drive" }), sec = secret({ required: kind === "drive" });
    const own = [field("Client ID", id), field("Client secret", sec)];
    if (kind === "drive") {
      rows.push(callout("info", "info", h("p", {}, "Google wants each owner to register Sidecar as an app of their own. Follow ",
        external("https://rclone.org/drive/#making-your-own-client-id", "these steps"), " in your Google account, choose “Desktop app”, then fill in the two values it gives you.")), ...own);
    } else {
      more.push(h("p", { class: "muted" }, `Not needed. If you registered your own app with ${K.label}, sign in through it.`), ...own);
    }
    rows.push(field(`Folder in ${K.label}`, folder, "Made if it isn't there yet."));
    Object.assign(get, { client_id: () => id.value, client_secret: () => sec.value });
  }

  const encrypt = h("input", { type: "checkbox", id: "sync-encrypt", checked: !!K.cloud, onchange: () => { old.hidden = !encrypt.checked; } });
  const oldKey = text();
  const old = h("div", { hidden: !K.cloud }, field("Key from before", oldKey, "Only if this folder was encrypted by a Sidecar already. Otherwise leave it empty, and you get a new key to save."));
  rows.push(h("div", { class: "field toggle" }, h("label", { class: "inline", for: "sync-encrypt" }, encrypt, icon("lock"), "Encrypt the files at the other end"),
    h("div", { class: "hint" }, K.cloud ? `${K.label} can't read the files or their names. You can open them only through a Sidecar or rclone, not in ${K.label}'s own app.`
      : "Leave this off to use the files there too, or to pass them on with Syncthing. On, they can be opened only through a Sidecar or rclone.")), old);
  get.encrypt = () => encrypt.checked;
  get.encryption_key = () => (encrypt.checked ? oldKey.value : "");

  const problem = h("div", { role: "alert" });
  const step = h("div", {});
  const go = h("button", { type: "submit" }, icon(K.signIn ? "log-in" : "plug"), K.signIn ? `Sign in to ${K.label}` : "Connect");
  const values = () => ({ kind, ...Object.fromEntries(Object.entries(get).map(([k, f]) => [k, f()])) });
  const inputs = h("div", { class: "sync-form" }, rows, more.length ? fold(`sync-more-${kind}`, "ellipsis", "More options", more) : null);

  /** Runs one step of connecting, with the form out of reach meanwhile. */
  async function attempt(b, label, fn) {
    const was = [...b.childNodes];
    b.disabled = true;
    b.replaceChildren(icon("refresh-cw"), label);
    problem.replaceChildren();
    try { await fn(); } catch (e) { problem.replaceChildren(callout("bad", "circle-x", e.message)); }
    b.disabled = false;
    b.replaceChildren(...was);
  }

  async function finished() {
    const made = sync.status && sync.status.connections.find((c) => c.name === name.value.trim());
    if (made && made.encrypted) await showKey(made.id).catch(() => {});
    toast(`${name.value.trim()} is connected. The first sync has started.`);
    location.hash = "#/sync";
  }

  function next(...content) {
    inputs.hidden = go.parentNode.hidden = true;
    step.replaceChildren(...content);
    const first = step.querySelector("h2");
    first.tabIndex = -1;
    first.focus();
  }
  function editAgain() { step.replaceChildren(); problem.replaceChildren(); inputs.hidden = go.parentNode.hidden = false; name.focus(); }
  const change = () => h("button", { type: "button", class: "ghost", onclick: editAgain }, "Go back");

  function confirmServer(fingerprint) {
    const yes = h("button", { type: "button", onclick: () => attempt(yes, "Connecting…", async () => {
      await sync.ask("connect", { connection: { ...values(), fingerprint } });
      await finished();
    }) }, icon("fingerprint-pattern"), "Yes, that's my server");
    next(h("h2", {}, icon("fingerprint-pattern"), "Is this your server?"),
      h("p", {}, `The computer at ${host.value.trim()} says this is its fingerprint:`), h("div", { class: "sync-copy" }, h("code", {}, fingerprint)),
      h("p", { class: "muted" }, "At home on your own network you can usually just say yes. To be sure, run this on the server and compare:"),
      copyable("ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub", "Command"),
      h("p", { class: "muted" }, "Sidecar remembers it, and stops if another computer ever answers in its place."),
      h("div", { class: "row addon-actions" }, yes, change()));
  }

  function finishSignIn(url) {
    const address = text({ inputmode: "url" });
    const done = h("button", { type: "button", onclick: () => attempt(done, "Connecting…", async () => {
      await sync.ask("finish_sign_in", { address: address.value });
      await finished();
    }) }, icon("check"), "Finish");
    next(h("h2", {}, icon("log-in"), `Sign in to ${K.label}`),
      h("ol", { class: "sync-steps" },
        h("li", {}, h("p", {}, `Open ${K.label}'s page and allow access.`), h("a", { class: "button", href: url, target: "_blank", rel: "noopener noreferrer" }, icon("external-link"), `Open ${K.label}`)),
        h("li", {}, h("p", {}, "Afterwards the browser shows a page that can't be reached. That's expected: its address holds the answer. It starts with ", h("code", {}, kind === "drive" ? "127.0.0.1:53682" : "localhost:53682"), ".")),
        h("li", {}, field("Copy the whole address of that page and paste it here", address))),
      h("div", { class: "row addon-actions" }, done, change()));
  }

  return h("form", { class: "card", onsubmit: (ev) => {
    ev.preventDefault();
    if (kind === "ssh") return attempt(go, "Looking for the server…", async () => confirmServer((await api("POST", "/api/sync", { do: "check_server", host: host.value, port: Number(port.value) || null })).fingerprint));
    if (K.signIn) return attempt(go, "Asking for the sign-in page…", async () => finishSignIn((await api("POST", "/api/sync", { do: "sign_in", connection: values() })).url));
    return attempt(go, "Connecting…", async () => { await sync.ask("connect", { connection: values() }); await finished(); });
  } }, inputs, step, problem, h("div", { class: "row addon-actions" }, go));
}
