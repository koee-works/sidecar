// Session view for the Remote page: a toolbar, the stage (terminal or remote screen) and
// in-page questions (trust this server? password?). No browser dialogs: they would stop
// the page while a session is running.

import { api, h, icon, toast } from "../core.js";
import { fact } from "../ui.js";

const SHORT = { ssh: "SSH", rdp: "RDP", vnc: "VNC" };

/**
 * Opens a session in `page`. `request` is {id} or {quick}; `info` is {name, kind,
 * needsPassword}. Calls `onClose(again)` when the session view closes; `again` is true when
 * the person asked to connect again.
 */
export function openSession(page, request, info, onClose) {
  const isSsh = info.kind === "ssh";
  const stage = h("div", { class: `remote-stage ${isSsh ? "is-term" : "is-desktop"}` });
  const overlay = h("div", { class: "remote-overlay", hidden: true });
  const statusText = h("span", { class: "remote-status sc-status sc-status--warn", role: "status", "aria-live": "polite" }, "Starting…");
  const tools = h("div", { class: "remote-tools row" });
  const backBtn = h("button", { type: "button", class: "ghost small", onclick: () => close() }, icon("arrow-left"), "Disconnect");
  const fullBtn = h("button", { type: "button", class: "ghost small", "aria-label": "Full screen", title: "Full screen", onclick: toggleFull }, icon("maximize"));
  const bar = h("div", { class: "remote-bar" },
    backBtn,
    h("div", { class: "remote-title" }, h("span", { class: "tag" }, SHORT[info.kind]), h("strong", { class: "name" }, info.name)),
    statusText, tools, fullBtn);
  const wrap = h("div", { class: "remote-session" }, bar, h("div", { class: "remote-stage-wrap" }, stage, overlay));
  page.append(wrap);
  document.body.classList.add("remote-active");

  let view = null;
  let closed = false;
  let ended = false;

  const ui = {
    status(text, state = "warn") {
      statusText.textContent = text;
      statusText.className = `remote-status sc-status sc-status--${state}`;
    },
    connected() { ui.status("Connected", "ok"); hideOverlay(); },
    tool(label, iconName, onClick, title) {
      const b = h("button", { type: "button", class: "ghost small", title: title || label, onclick: onClick }, icon(iconName), label);
      tools.append(b);
      return b;
    },
    /** Asks for a password or a prompt's answer. Resolves to the text, or null. */
    prompt({ text, echo, retry, intro }) {
      return new Promise((resolve) => {
        const input = h("input", { type: echo ? "text" : "password", autocomplete: "off", spellcheck: "false" });
        const done = (v) => { hideOverlay(); resolve(v); if (v === null) close(); };
        showOverlay(h("form", { class: "card remote-ask", onsubmit: (e) => { e.preventDefault(); done(input.value); } },
          h("h2", {}, icon("lock"), retry ? "That didn't work. Try again" : "Sign in"),
          intro ? h("p", { class: "muted" }, intro) : null,
          h("div", { class: "field" }, h("label", {}, text || "Password", input)),
          h("div", { class: "row" }, h("button", { type: "submit" }, "Sign in"),
            h("button", { type: "button", class: "ghost", onclick: () => done(null) }, "Cancel"))));
        input.focus();
      });
    },
    /** Asks whether to trust a server seen for the first time. */
    hostkey(m) {
      if (m.changed) {
        showOverlay(h("div", { class: "card remote-ask" },
          h("h2", { class: "bad" }, icon("triangle-alert"), "This server's identity changed"),
          h("p", {}, `${m.host} answered with a different key than last time. That happens after reinstalling a server, but it is also what someone intercepting the connection would look like, so Sidecar didn't connect.`),
          h("dl", { class: "facts" }, fact("fingerprint-pattern", "Now", m.fingerprint, "remote-fp"),
            fact("history", "Before", m.previous, "remote-fp")),
          h("p", { class: "muted" }, "If you know why it changed, remove the old key under Trusted servers and connect again."),
          h("div", { class: "row" }, h("button", { type: "button", onclick: () => close() }, icon("arrow-left"), "Back to connections"))));
        ended = true;
        return Promise.resolve(false);
      }
      return new Promise((resolve) => {
        const done = (yes) => { hideOverlay(); resolve(yes); if (!yes) close(); };
        showOverlay(h("div", { class: "card remote-ask" },
          h("h2", {}, icon("fingerprint-pattern"), "First time connecting to this server"),
          h("p", {}, `Check that this fingerprint matches ${m.host}. On the server, `, h("code", {}, "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub"), " shows it."),
          h("dl", { class: "facts" }, fact("server", "Server", `${m.host}:${m.port}`),
            fact("key-round", "Key", m.algorithm), fact("fingerprint-pattern", "Fingerprint", m.fingerprint, "remote-fp")),
          h("div", { class: "row" }, h("button", { type: "button", onclick: () => done(true) }, icon("check"), "Trust and connect"),
            h("button", { type: "button", class: "ghost", onclick: () => done(false) }, "Cancel"))));
      });
    },
    /** The session is over (or never started): say why and offer the way back. */
    ended(text, bad = false) {
      if (closed) return;
      ui.status(bad ? "Not connected" : "Disconnected", bad ? "bad" : "info");
      if (ended) return;
      ended = true;
      showOverlay(h("div", { class: "card remote-ask" },
        h("h2", { class: bad ? "bad" : "" }, icon(bad ? "circle-x" : "unplug"), bad ? "Couldn't connect" : "Session ended"),
        text ? h("p", {}, text) : null,
        h("div", { class: "row" },
          h("button", { type: "button", onclick: () => close() }, icon("arrow-left"), "Back to connections"),
          h("button", { type: "button", class: "ghost", onclick: () => close(true) }, icon("refresh-cw"), "Connect again"))));
    },
  };

  function showOverlay(node) { overlay.replaceChildren(node); overlay.hidden = false; }
  function hideOverlay() { overlay.hidden = true; overlay.replaceChildren(); if (view) view.focus(); }

  async function toggleFull() {
    if (document.fullscreenElement) { await document.exitFullscreen().catch(() => {}); return; }
    try {
      await wrap.requestFullscreen({ navigationUI: "hide" });
      // Chrome and Edge let a full-screen page keep shortcuts like Alt+Tab and Esc.
      if (navigator.keyboard && navigator.keyboard.lock) await navigator.keyboard.lock().catch(() => {});
    } catch { toast("This browser won't go full screen here."); }
    if (view) view.focus();
  }
  const onFull = () => {
    const on = document.fullscreenElement === wrap;
    fullBtn.replaceChildren(icon(on ? "minimize" : "maximize"));
    fullBtn.setAttribute("aria-label", on ? "Leave full screen" : "Full screen");
    if (!on && navigator.keyboard && navigator.keyboard.unlock) navigator.keyboard.unlock();
  };
  document.addEventListener("fullscreenchange", onFull);

  function close(again = false) {
    if (closed) return;
    closed = true;
    document.removeEventListener("fullscreenchange", onFull);
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    if (view) view.close();
    document.body.classList.remove("remote-active");
    wrap.remove();
    onClose(again === true);
  }

  (async () => {
    try {
      ui.status("Loading…");
      const mod = isSsh ? await import("./terminal.js") : await import("./desktop.js");
      if (closed) return;
      view = await (isSsh ? mod.createTerminal(stage, ui) : mod.createDesktop(stage, ui));
      if (closed) { view.close(); return; }
      let password;
      if (info.needsPassword) {
        password = await ui.prompt({ text: "Password", echo: false, intro: `For ${info.name}.` });
        if (password === null || closed) return;
      }
      ui.status("Connecting…");
      const size = view.size();
      const body = { ...request, ...size, timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || "" };
      if (password !== undefined) body.password = password;
      const t = await api("POST", "/api/remote/sessions", body);
      if (closed) return;
      view.connect(t.ticket);
    } catch (e) {
      ui.ended(e.message, true);
    }
  })();

  return { close };
}
