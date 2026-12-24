// Remote page: saved SSH, RDP and VNC connections, SSH keys and trusted servers. Opening a
// connection swaps the page for a session view (remote/session.js).
//
// The browser only ever sees public facts here: saved passwords and private keys stay in
// the vault on the Sidecar, which fills them in when a session starts.

import { api, errorBox, h, icon, skeleton, timeAgo, toast } from "../core.js";
import { vault, vaultGate } from "../vault.js";
import { fold, pageHead, sections, subgrid } from "../ui.js";
import { openSession } from "../remote/session.js";

const KINDS = { ssh: "SSH", rdp: "Remote desktop (RDP)", vnc: "Screen sharing (VNC)" };
const SHORT = { ssh: "SSH", rdp: "RDP", vnc: "VNC" };
const PORTS = { ssh: 22, rdp: 3389, vnc: 5900 };
const KIND_ICON = { ssh: "square-terminal", rdp: "monitor", vnc: "screen-share" };
const AUTH = { key: "SSH key", password: "Saved password", ask: "Ask each time", none: "No password" };

export function renderRemote(main) {
  const content = h("div", {});
  const head = pageHead("monitor", "Remote", "Reach your own computers and servers over SSH or remote desktop. Nothing is installed on this computer.");
  const page = h("div", { class: "page" }, head, content);
  main.append(page);
  let app = null;
  let shown = null;

  const show = () => {
    if (shown === vault.state) return;
    shown = vault.state;
    if (app) { app.destroy(); app = null; }
    content.replaceChildren();
    if (vault.state !== "unlocked") content.append(vaultGate(show));
    else app = remoteApp(content, head);
  };
  const onVault = () => show();

  content.append(skeleton(4));
  vault.refresh().then(show).catch((e) => content.replaceChildren(errorBox(e)));
  vault.listeners.add(onVault);
  return () => {
    vault.listeners.delete(onVault);
    if (app) app.destroy();
  };
}

/** "karl@nas.local:2222" -> {username, host, port}. IPv6 goes in brackets: [fd7a::1]:22. */
export function parseTarget(text) {
  let s = text.trim();
  let username = "";
  const at = s.lastIndexOf("@");
  if (at > 0) { username = s.slice(0, at); s = s.slice(at + 1); }
  let host = s, port = null;
  const v6 = s.match(/^\[([^\]]+)\](?::(\d+))?$/);
  if (v6) { host = v6[1]; port = v6[2] ? Number(v6[2]) : null; }
  else {
    const m = s.match(/^([^:]+):(\d+)$/);
    if (m) { host = m[1]; port = Number(m[2]); }
  }
  return { username, host, port };
}

function remoteApp(page, head) {
  let data = null;
  let session = null;
  let editing = null; // connection being edited, {} for a new one
  const listBox = h("div", {}, skeleton(3));
  const editorBox = h("div", {});
  const keysBox = h("div", {});
  const hostsBox = h("div", {});
  const notice = h("div", {});

  const newBtn = h("button", { type: "button", class: "ghost small", onclick: () => edit({}) }, icon("plus"), "New connection");
  const genBtn = h("button", { type: "button", class: "ghost small", onclick: generateKey }, icon("key-round"), "New key");

  // ---- quick connect: one line, nothing saved
  const qKind = h("select", { "aria-label": "Type" },
    Object.entries(SHORT).map(([k, v]) => h("option", { value: k }, v)));
  const qTarget = h("input", { type: "text", placeholder: "user@computer or address", "aria-label": "Computer", autocomplete: "off", spellcheck: "false" });
  const qBtn = h("button", { type: "submit" }, icon("plug"), "Connect");
  const quick = h("form", { class: "remote-quick", onsubmit: (e) => { e.preventDefault(); quickConnect(); } }, qKind, qTarget, qBtn);

  const listView = h("div", { class: "page-inner" },
    notice,
    sections(
      h("section", { class: "card", "aria-labelledby": "rc-title" },
        h("div", { class: "card-head" }, h("h2", { id: "rc-title" }, icon("monitor"), "Connections"), newBtn),
        quick, editorBox, listBox),
      h("section", { class: "card", "aria-labelledby": "rk-title" },
        h("div", { class: "card-head" }, h("h2", { id: "rk-title" }, icon("key-round"), "SSH keys"), genBtn),
        keysBox),
      h("section", { class: "card", "aria-labelledby": "rh-title" },
        h("div", { class: "card-head" }, h("h2", { id: "rh-title" }, icon("fingerprint-pattern"), "Trusted servers")),
        hostsBox),
      helpCard()));
  page.append(listView);

  async function load() {
    try {
      data = await api("GET", "/api/remote");
      draw();
    } catch (e) {
      listBox.replaceChildren(errorBox(e));
    }
  }

  function draw() {
    notice.replaceChildren();
    if (!data.desktop_available) {
      notice.append(h("div", { class: "sc-notice sc-notice--warn remote-notice", role: "status" }, icon("triangle-alert"),
        h("div", {}, "Remote desktop (RDP and VNC) isn't running on the Sidecar. SSH works. ",
          "Run ", h("code", {}, "sudo apt install guacd"), " on the Sidecar, or reinstall with the latest image.")));
    }
    drawList();
    drawKeys();
    drawHosts();
  }

  function drawList() {
    const conns = data.connections;
    if (!conns.length) {
      listBox.replaceChildren(h("p", { class: "empty" }, "No saved connections yet. Type an address above to connect once, or save one with New connection."));
      return;
    }
    listBox.replaceChildren(h("ul", { class: "list remote-list" }, conns.map((c) => {
      const del = armedButton("Delete", async () => {
        try { await api("DELETE", `/api/remote/connections/${c.id}`); toast(`Deleted ${c.name}.`); load(); }
        catch (e) { toast(e.message); }
      });
      const where = `${c.username ? `${c.username}@` : ""}${c.host.includes(":") ? `[${c.host}]` : c.host}${c.port !== PORTS[c.kind] ? `:${c.port}` : ""}`;
      return h("li", {},
        h("div", { class: "sc-row-main" }, icon(KIND_ICON[c.kind]),
          h("div", { class: "remote-name" },
            h("div", { class: "name" }, c.name, h("span", { class: "tag" }, SHORT[c.kind])),
            h("div", { class: "meta" }, where, ` · ${AUTH[c.auth]}`, c.last_used ? ` · used ${timeAgo(c.last_used)}` : ""))),
        h("div", { class: "row" },
          h("button", { type: "button", class: "small", onclick: () => connect(c) }, icon("plug"), "Connect"),
          h("button", { type: "button", class: "ghost small", "aria-label": `Edit ${c.name}`, onclick: () => edit(c) }, icon("pencil")),
          del));
    })));
  }

  function drawKeys() {
    const keys = data.keys;
    const importFold = fold("remote-import", "upload", "Import a key you already have", importForm());
    if (!keys.length) {
      keysBox.replaceChildren(
        h("p", { class: "empty" }, "No keys yet. A key lets the Sidecar sign in to servers without a password. Make one, then add its public line to ~/.ssh/authorized_keys on each server."),
        importFold);
      return;
    }
    keysBox.replaceChildren(h("ul", { class: "list" }, keys.map((k) => {
      const del = armedButton("Delete", async () => {
        try { await api("DELETE", `/api/remote/keys/${k.id}`); toast(`Deleted ${k.name}.`); load(); }
        catch (e) { toast(e.message); }
      });
      return h("li", {},
        h("div", { class: "sc-row-main" }, icon("key-round"),
          h("div", { class: "remote-name" },
            h("div", { class: "name" }, k.name, h("span", { class: "tag" }, k.algorithm.replace("ssh-", ""))),
            h("div", { class: "meta remote-fp" }, k.fingerprint))),
        h("div", { class: "row" },
          h("button", { type: "button", class: "ghost small", onclick: () => copy(k.public, "Public key copied. Paste it into ~/.ssh/authorized_keys on the server.") }, icon("copy"), "Copy public key"),
          del));
    })), importFold);
  }

  function drawHosts() {
    const hosts = data.known_hosts;
    if (!hosts.length) {
      hostsBox.replaceChildren(h("p", { class: "empty" }, "Servers you trust the first time you connect over SSH appear here. If a server's key ever changes, Sidecar refuses to connect until you remove the old one."));
      return;
    }
    hostsBox.replaceChildren(h("ul", { class: "list" }, hosts.map((k) => {
      const del = armedButton("Forget", async () => {
        try { await api("DELETE", `/api/remote/known-hosts/${k.id}`); load(); }
        catch (e) { toast(e.message); }
      });
      return h("li", {},
        h("div", { class: "sc-row-main" }, icon("server"),
          h("div", { class: "remote-name" },
            h("div", { class: "name" }, `${k.host}${k.port !== 22 ? `:${k.port}` : ""}`, h("span", { class: "tag" }, k.algorithm.replace("ssh-", ""))),
            h("div", { class: "meta remote-fp" }, k.fingerprint, ` · added ${timeAgo(k.added)}`))),
        del);
    })));
  }

  // ---- editor (new or existing connection), inline above the list
  function edit(c) {
    editing = c;
    const isNew = !c.id;
    const f = {
      name: h("input", { type: "text", value: c.name || "", placeholder: "Optional, e.g. Home NAS", autocomplete: "off" }),
      kind: h("select", {}, Object.entries(KINDS).map(([k, v]) => h("option", { value: k, selected: (c.kind || "ssh") === k }, v))),
      host: h("input", { type: "text", value: c.host || "", placeholder: "nas.local, 192.168.1.20 or a Tailscale name", autocomplete: "off", spellcheck: "false", required: true }),
      port: h("input", { type: "text", inputmode: "numeric", value: c.port ? String(c.port) : "", autocomplete: "off" }),
      username: h("input", { type: "text", value: c.username || "", autocomplete: "off", spellcheck: "false" }),
      domain: h("input", { type: "text", value: c.domain || "", placeholder: "Optional", autocomplete: "off" }),
      auth: h("select", {}),
      key: h("select", {}),
      password: h("input", { type: "password", autocomplete: "new-password", placeholder: c.has_password ? "Saved. Type to replace it." : "" }),
      security: h("select", {}, [["any", "Automatic"], ["nla", "NLA (Windows default)"], ["tls", "TLS"], ["rdp", "Standard RDP"]]
        .map(([v, l]) => h("option", { value: v, selected: (c.security || "any") === v }, l))),
      ignoreCert: h("input", { type: "checkbox", checked: c.ignore_cert !== false }),
    };
    for (const k of data.keys) f.key.append(h("option", { value: k.id, selected: c.key_id === k.id }, k.name));
    const err = h("div", { class: "error-text", role: "alert" });
    const field = (label, input, hint, cls) => h("div", { class: `field ${cls || ""}` }, h("label", {}, label, input), hint ? h("div", { class: "hint" }, hint) : null);
    const rows = {
      domain: field("Domain", f.domain, null, "rdp-only"),
      key: field("Key", f.key, data.keys.length ? null : "Make a key under SSH keys first."),
      password: field("Password", f.password, "Kept encrypted in the vault on the Sidecar."),
      security: field("Security", f.security, null),
      cert: h("label", { class: "inline remote-check" }, f.ignoreCert, "Accept the computer's own certificate (Windows uses one unless you set up another)"),
    };
    const sync = () => {
      const kind = f.kind.value;
      const options = kind === "ssh" ? ["key", "password", "ask"] : ["password", "ask", "none"];
      const current = f.auth.value || c.auth || (kind === "ssh" && data.keys.length ? "key" : "ask");
      f.auth.replaceChildren(...options.map((a) => h("option", { value: a, selected: a === current }, AUTH[a])));
      if (!options.includes(f.auth.value)) f.auth.value = options[0];
      f.port.placeholder = String(PORTS[kind]);
      f.username.placeholder = { ssh: "Your account on that computer", rdp: "Windows account, e.g. karl or karl@outlook.com", vnc: "Only if the server asks (a Mac does)" }[kind];
      rows.domain.hidden = kind !== "rdp";
      rows.security.hidden = kind !== "rdp";
      rows.cert.hidden = kind !== "rdp";
      rows.key.hidden = f.auth.value !== "key";
      rows.password.hidden = f.auth.value !== "password";
    };
    f.kind.addEventListener("change", sync);
    f.auth.addEventListener("change", sync);

    const save = h("button", { type: "submit" }, icon("check"), isNew ? "Save" : "Save changes");
    const form = h("form", { class: "remote-editor", onsubmit: async (e) => {
      e.preventDefault();
      err.textContent = "";
      const port = f.port.value.trim();
      if (port && !/^\d{1,5}$/.test(port)) { err.textContent = "The port is a number, like 22."; return; }
      const body = {
        name: f.name.value, kind: f.kind.value, host: f.host.value, port: port ? Number(port) : null,
        username: f.username.value, auth: f.auth.value, key_id: f.auth.value === "key" ? f.key.value || null : null,
        password: f.auth.value === "password" && f.password.value ? f.password.value : null,
        domain: f.domain.value, security: f.security.value, ignore_cert: f.ignoreCert.checked,
      };
      save.disabled = true;
      try {
        if (isNew) await api("POST", "/api/remote/connections", body);
        else await api("PUT", `/api/remote/connections/${c.id}`, body);
        f.password.value = "";
        close();
        toast(isNew ? "Saved." : "Changes saved.");
        load();
      } catch (ex) { err.textContent = ex.message; }
      finally { save.disabled = false; }
    } },
      h("h3", {}, icon(isNew ? "plus" : "pencil"), isNew ? "New connection" : `Edit ${c.name}`),
      subgrid(
        h("div", {}, field("Type", f.kind), field("Computer", f.host), field("Port", f.port, "Leave empty for the usual one."), field("Name", f.name)),
        h("div", {}, field("User name", f.username), rows.domain, field("Sign in with", f.auth), rows.key, rows.password, rows.security, rows.cert)),
      err,
      h("div", { class: "row" }, save, h("button", { type: "button", class: "ghost", onclick: close }, "Cancel")));
    sync();
    editorBox.replaceChildren(form);
    f.host.focus();
    function close() { editing = null; editorBox.replaceChildren(); }
  }

  // ---- keys
  async function generateKey() {
    const name = `Sidecar ${new Date().toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" })}`;
    genBtn.disabled = true;
    try {
      const k = await api("POST", "/api/remote/keys", { name });
      await load();
      copy(k.public, "New key made, and its public line copied. Add it to ~/.ssh/authorized_keys on your servers.");
    } catch (e) { toast(e.message); }
    finally { genBtn.disabled = false; }
  }

  function importForm() {
    const name = h("input", { type: "text", placeholder: "e.g. Laptop key", autocomplete: "off" });
    const text = h("textarea", { rows: 5, placeholder: "-----BEGIN OPENSSH PRIVATE KEY-----", spellcheck: "false", class: "remote-keytext" });
    const pass = h("input", { type: "password", autocomplete: "off", placeholder: "Only if the key has one" });
    const err = h("div", { class: "error-text", role: "alert" });
    const btn = h("button", { type: "submit", class: "ghost" }, icon("upload"), "Import");
    return h("form", { onsubmit: async (e) => {
      e.preventDefault();
      err.textContent = "";
      btn.disabled = true;
      try {
        await api("POST", "/api/remote/keys/import", { name: name.value, private_key: text.value, passphrase: pass.value });
        text.value = ""; pass.value = ""; name.value = "";
        toast("Key imported.");
        load();
      } catch (ex) { err.textContent = ex.message; }
      finally { btn.disabled = false; }
    } },
      h("p", { class: "muted remote-help-text" }, "Paste a private key (for example the contents of ~/.ssh/id_ed25519). It's stored encrypted in the vault and never sent back to a browser."),
      subgrid(h("div", { class: "field" }, h("label", {}, "Name", name)), h("div", { class: "field" }, h("label", {}, "Passphrase", pass))),
      h("div", { class: "field" }, h("label", {}, "Private key", text)),
      err, btn);
  }

  // ---- connecting
  async function quickConnect() {
    const t = parseTarget(qTarget.value);
    if (!t.host) { qTarget.focus(); return; }
    const kind = qKind.value;
    if (kind === "ssh" && !t.username) { toast("Add the user name, like karl@server."); qTarget.focus(); return; }
    start({ quick: { kind, host: t.host, port: t.port, username: t.username, auth: "ask" } },
      { name: qTarget.value.trim(), kind, needsPassword: kind !== "ssh" });
  }

  function connect(c) {
    start({ id: c.id }, { name: c.name, kind: c.kind, needsPassword: c.kind !== "ssh" && c.auth === "ask" });
  }

  function start(request, info) {
    if (session) return;
    // A session has its own title, the connection's name, and needs the room.
    head.hidden = listView.hidden = true;
    session = openSession(page, request, info, (again) => {
      session = null;
      if (again) { start(request, info); return; }
      head.hidden = listView.hidden = false;
      load();
    });
  }

  function copy(text, msg) {
    navigator.clipboard.writeText(text).then(() => toast(msg), () => {
      // No clipboard permission (plain HTTP or an older browser): show it to copy by hand.
      const ta = h("textarea", { class: "remote-keytext", rows: 3, readonly: true }, text);
      keysBox.prepend(h("div", { class: "field" }, h("label", {}, "Public key (select and copy)", ta)));
      ta.select();
    });
  }

  load();
  return {
    destroy() { if (session) session.close(); },
  };
}

/** A button that needs two clicks: the first arms it (as in Notes and Files). */
function armedButton(label, onConfirm) {
  let armed = false, timer = null;
  const b = h("button", { type: "button", class: "danger small", "aria-label": label }, icon("trash-2"));
  b.addEventListener("click", () => {
    if (!armed) {
      armed = true;
      b.classList.add("armed");
      b.replaceChildren(icon("trash-2"), `${label}?`);
      timer = setTimeout(() => { armed = false; b.classList.remove("armed"); b.replaceChildren(icon("trash-2")); }, 4000);
      return;
    }
    clearTimeout(timer);
    onConfirm();
  });
  return b;
}

function helpCard() {
  const li = (strong, ...rest) => h("li", {}, h("strong", {}, strong), " ", ...rest);
  return h("section", { class: "card", "aria-labelledby": "rhelp-title" },
    h("div", { class: "card-head" }, h("h2", { id: "rhelp-title" }, icon("info"), "Help")),
    fold("remote-help-home", "house", "Reaching computers at home",
      h("p", { class: "remote-help-text" }, "Connect the Sidecar's VPN (Network > Tailscale or another VPN), then use the computer's VPN name or address, like ",
        h("code", {}, "nas"), " or ", h("code", {}, "100.101.102.103"), ". On the same Wi-Fi as the computer, its local name or address works too.")),
    fold("remote-help-setup", "power", "Turning on remote access",
      h("ul", { class: "remote-help-list" },
        li("Windows:", "Settings > System > Remote Desktop (Pro, Enterprise and Education editions). Sign in with your Windows account name and password."),
        li("Mac:", "System Settings > General > Sharing > Screen Sharing, then choose Screen sharing (VNC) here and sign in with your Mac account. Turn on Remote Login for SSH."),
        li("Linux:", "SSH needs openssh-server. For a desktop, install xrdp (RDP) or a VNC server such as wayvnc or x11vnc."))),
    fold("remote-help-keys", "keyboard", "Keyboard, clipboard and full screen",
      h("ul", { class: "remote-help-list" },
        li("Keys:", "Click into the session first. Full screen lets the session have shortcuts like Alt+Tab in Chrome and Edge. Use the Ctrl+Alt+Del button for that one."),
        li("Clipboard:", "Send clipboard types this computer's clipboard into the session. Text copied in a desktop session comes back to this computer's clipboard when the browser allows it."),
        li("Terminal:", "Ctrl+Shift+C copies the selection and Ctrl+Shift+V pastes."))));
}
