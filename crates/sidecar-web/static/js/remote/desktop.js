// Remote desktop (RDP and VNC): guacamole-common-js draws the remote screen and sends keys
// and the mouse. The Sidecar runs guacd and passes Guacamole instructions over a WebSocket
// (src/guac.rs), filling in the password itself.
//
// guacamole-common-js is third-party code (Apache-2.0), loaded only when a desktop opens.
// The copy lives in static/vendor, made by design/build_vendor.py.

import { toast } from "../core.js";

const STATE = { IDLE: 0, CONNECTING: 1, WAITING: 2, CONNECTED: 3, DISCONNECTING: 4, DISCONNECTED: 5 };
// X11 keysyms for the Ctrl+Alt+Del button.
const CTRL = 0xffe3, ALT = 0xffe9, DEL = 0xffff;

export async function createDesktop(stage, ui) {
  const { default: Guacamole } = await import("/assets/vendor/guacamole-common.mjs");
  const holder = document.createElement("div");
  holder.className = "remote-display";
  holder.tabIndex = 0;
  holder.setAttribute("aria-label", "Remote screen. Click to type into it.");
  stage.append(holder);

  let client = null;
  let keyboard = null;
  let live = false;
  let finished = false;
  let resizeTimer = null;
  let lastClipboard = "";

  // The remote screen is sized in CSS pixels, not device pixels: on a high-DPI laptop that
  // is a little softer, but it is up to four times less for the Pi to encode and send.
  const dpr = 1;
  const stageSize = () => ({
    width: Math.max(320, Math.floor(stage.clientWidth * dpr)),
    height: Math.max(200, Math.floor(stage.clientHeight * dpr)),
  });

  // Scale the remote screen to fit the stage, never larger than 1:1 in CSS pixels.
  function fitDisplay() {
    if (!client) return;
    const d = client.getDisplay();
    const w = d.getWidth(), h = d.getHeight();
    if (!w || !h) return;
    d.scale(Math.min(stage.clientWidth / w, stage.clientHeight / h, 1));
  }

  const ro = new ResizeObserver(() => {
    fitDisplay();
    clearTimeout(resizeTimer);
    // RDP follows the window size; VNC servers decide their own size.
    resizeTimer = setTimeout(() => { if (client && live) { const s = stageSize(); client.sendSize(s.width, s.height); } }, 400);
  });
  ro.observe(stage);

  function sendKeys(...keys) {
    if (!client || !live) return;
    for (const k of keys) client.sendKeyEvent(1, k);
    for (const k of keys.reverse()) client.sendKeyEvent(0, k);
    holder.focus();
  }

  async function sendClipboard() {
    let text;
    try { text = await navigator.clipboard.readText(); }
    catch { toast("The browser blocked the clipboard. Allow it in the address bar, then try again."); return; }
    if (!client || !live) return;
    const stream = client.createClipboardStream("text/plain");
    const writer = new Guacamole.StringWriter(stream);
    writer.sendText(text);
    writer.sendEnd();
    lastClipboard = text;
    toast(text ? "Clipboard sent. Paste it in the session." : "This computer's clipboard is empty.");
    holder.focus();
  }

  ui.tool("Ctrl+Alt+Del", "keyboard", () => sendKeys(CTRL, ALT, DEL), "Send Ctrl+Alt+Del");
  ui.tool("Send clipboard", "clipboard-paste", sendClipboard, "Put this computer's clipboard text into the session");

  function finish(text, bad) {
    if (finished) return;
    finished = true;
    live = false;
    if (keyboard) { keyboard.onkeydown = keyboard.onkeyup = null; keyboard.reset(); }
    ui.ended(text, bad);
  }

  return {
    size() {
      const s = stageSize();
      return { width: s.width, height: s.height, dpi: Math.round(96 * dpr) };
    },
    connect(ticket) {
      const tunnel = new Guacamole.WebSocketTunnel("/api/remote/desktop");
      client = new Guacamole.Client(tunnel);
      const display = client.getDisplay();
      holder.append(display.getElement());
      display.onresize = fitDisplay;

      client.onstatechange = (s) => {
        if (s === STATE.WAITING) ui.status("Signing in…");
        if (s === STATE.CONNECTED) { live = true; ui.connected(); fitDisplay(); holder.focus(); }
        if (s === STATE.DISCONNECTED) finish(live ? "The remote computer closed the session." : "", false);
      };
      client.onerror = (status) => {
        finish(status && status.message && !/^\d+$/.test(status.message) ? status.message : "The connection failed.", !live);
      };
      tunnel.onerror = (status) => {
        if (!live) finish(status && status.message && !/^\d+$/.test(status.message) ? status.message : "Couldn't reach the Sidecar's remote desktop service.", true);
      };
      // Text copied in the session: put it on this computer's clipboard if the browser lets us.
      client.onclipboard = (stream, mimetype) => {
        if (!/^text\//.test(mimetype)) return;
        const reader = new Guacamole.StringReader(stream);
        let text = "";
        reader.ontext = (t) => { text += t; };
        reader.onend = () => {
          if (!text || text === lastClipboard) return;
          lastClipboard = text;
          navigator.clipboard.writeText(text).catch(() => { /* needs focus and permission; the session still has it */ });
        };
      };

      const mouse = new Guacamole.Mouse(display.getElement());
      mouse.onEach(["mousedown", "mousemove", "mouseup"], (e) => { if (live) client.sendMouseState(e.state, true); });
      mouse.on("mouseout", () => display.showCursor(false));
      // Touch screens: tap to click, drag to move, like a laptop touchpad on the remote screen.
      const touch = new Guacamole.Mouse.Touchscreen(display.getElement());
      touch.onEach(["mousedown", "mousemove", "mouseup"], (e) => { if (live) client.sendMouseState(e.state, true); });

      keyboard = new Guacamole.Keyboard(holder);
      keyboard.onkeydown = (k) => { if (live) client.sendKeyEvent(1, k); return !live; };
      keyboard.onkeyup = (k) => { if (live) client.sendKeyEvent(0, k); };
      holder.addEventListener("mousedown", () => holder.focus());

      client.connect(`ticket=${encodeURIComponent(ticket)}`);
    },
    focus() { holder.focus(); },
    close() {
      finished = true;
      live = false;
      ro.disconnect();
      clearTimeout(resizeTimer);
      if (keyboard) { keyboard.onkeydown = keyboard.onkeyup = null; keyboard.reset(); }
      if (client) { client.onstatechange = client.onerror = null; client.disconnect(); }
      holder.remove();
    },
  };
}
