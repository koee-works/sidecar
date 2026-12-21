// SSH terminal: xterm.js in the page, the SSH client on the Sidecar (src/ssh.rs), joined by a
// WebSocket. Binary frames carry terminal bytes; JSON text frames carry everything else.
//
// xterm.js is third-party code (MIT), loaded only when a terminal opens. Copies live in
// static/vendor, made by design/build_vendor.py.

import { toast } from "../core.js";

let xtermCss = null;
function loadCss() {
  if (xtermCss) return;
  xtermCss = document.createElement("link");
  xtermCss.rel = "stylesheet";
  xtermCss.href = "/assets/vendor/xterm.css";
  document.head.append(xtermCss);
}

/**
 * xterm.js writes some of its CSS into <style> elements, which the page's
 * Content-Security-Policy (no inline styles) blocks. While a terminal is open, hand xterm
 * an inert <sc-style> element instead (the browser never parses it, so nothing is blocked
 * or logged) and copy its text into a constructed stylesheet, which the policy allows
 * because only page script can make one.
 */
function captureStyles() {
  const sheets = new Map();
  const realCreate = document.createElement;
  document.createElement = function (tag, opts) {
    if (String(tag).toLowerCase() === "style") {
      const el = realCreate.call(document, "sc-style", opts);
      el.hidden = true;
      return el;
    }
    return realCreate.call(document, tag, opts);
  };
  const sync = () => {
    for (const el of document.querySelectorAll("sc-style")) {
      let sheet = sheets.get(el);
      if (!sheet) {
        sheet = new CSSStyleSheet();
        sheets.set(el, sheet);
        document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
      }
      try { sheet.replaceSync(el.textContent || ""); } catch { /* keep the last good rules */ }
    }
    // Drop sheets whose element xterm removed.
    for (const [el, sheet] of sheets) {
      if (!el.isConnected) {
        sheets.delete(el);
        document.adoptedStyleSheets = document.adoptedStyleSheets.filter((s) => s !== sheet);
      }
    }
  };
  const mo = new MutationObserver(sync);
  mo.observe(document.body, { subtree: true, childList: true, characterData: true });
  return {
    sync,
    release() {
      document.createElement = realCreate;
      mo.disconnect();
      const mine = new Set(sheets.values());
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter((s) => !mine.has(s));
    },
  };
}

function hardwareWebgl() {
  try {
    const gl = document.createElement("canvas").getContext("webgl2");
    if (!gl) return false;
    const info = gl.getExtension("WEBGL_debug_renderer_info");
    const renderer = info ? String(gl.getParameter(info.UNMASKED_RENDERER_WEBGL)) : "";
    gl.getExtension("WEBGL_lose_context")?.loseContext();
    return !/swiftshader|llvmpipe|softpipe|software|microsoft basic render/i.test(renderer);
  } catch { return false; }
}

/** Terminal colours from the current Sidecar theme. */
function themeColors() {
  const css = getComputedStyle(document.documentElement);
  const v = (name) => css.getPropertyValue(`--sc-${name}`).trim();
  return {
    background: v("color-surface"),
    foreground: v("color-text"),
    cursor: v("color-accent"),
    cursorAccent: v("color-surface"),
    selectionBackground: v("color-accent-subtle"),
    selectionForeground: v("color-text"),
  };
}

export async function createTerminal(stage, ui) {
  loadCss();
  const [{ Terminal }, { FitAddon }] = await Promise.all([
    import("/assets/vendor/xterm.mjs"),
    import("/assets/vendor/addon-fit.mjs"),
  ]);
  const styles = captureStyles();
  const css = getComputedStyle(document.documentElement);
  const term = new Terminal({
    fontFamily: css.getPropertyValue("--sc-font-family-mono").trim() || "monospace",
    fontSize: 14,
    lineHeight: 1.15,
    cursorBlink: true,
    scrollback: 5000,
    theme: themeColors(),
    // Keeps ANSI colours readable on light themes too.
    minimumContrastRatio: 4.5,
    allowProposedApi: false,
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(stage);
  // Draw with WebGL where the browser has a real GPU: faster, and it needs no inline styles.
  // Software WebGL (virtual machines, some locked-down PCs) can draw nothing at all on
  // high-DPI screens, so those get xterm's built-in renderer.
  let webgl = false;
  if (hardwareWebgl()) {
    try {
      const { WebglAddon } = await import("/assets/vendor/addon-webgl.mjs");
      const gl = new WebglAddon();
      gl.onContextLoss(() => { gl.dispose(); term.options.minimumContrastRatio = 1; });
      term.loadAddon(gl);
      webgl = true;
    } catch { /* fall back to the DOM renderer */ }
  }
  // The DOM renderer does contrast fixes and 24-bit colours with inline style attributes,
  // which the page's policy blocks: there, keep to the theme's palette.
  if (!webgl) term.options.minimumContrastRatio = 1;
  styles.sync();
  fit.fit();

  // Follow theme changes (Settings > Appearance, or the system going dark).
  const themeWatch = new MutationObserver(() => { term.options.theme = themeColors(); });
  themeWatch.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme", "data-palette"] });
  const media = window.matchMedia("(prefers-color-scheme: dark)");
  const onMedia = () => { term.options.theme = themeColors(); };
  media.addEventListener("change", onMedia);

  let ws = null;
  let live = false;
  let resizeTimer = null;
  const enc = new TextEncoder();
  const send = (obj) => { if (ws && ws.readyState === 1) ws.send(JSON.stringify(obj)); };

  // Ctrl+Shift+C / Ctrl+Shift+V copy and paste, like desktop terminals. Plain Ctrl+C stays ^C.
  term.attachCustomKeyEventHandler((e) => {
    if (e.type !== "keydown" || !e.ctrlKey || !e.shiftKey) return true;
    if (e.code === "KeyC") {
      const sel = term.getSelection();
      if (sel) navigator.clipboard.writeText(sel).catch(() => toast("The browser blocked the clipboard."));
      return false;
    }
    if (e.code === "KeyV") {
      navigator.clipboard.readText().then((t) => term.paste(t)).catch(() => toast("The browser blocked the clipboard. Try Ctrl+V."));
      return false;
    }
    return true;
  });

  term.onData((d) => { if (live && ws && ws.readyState === 1) ws.send(enc.encode(d)); });
  term.onBinary((d) => {
    if (!live || !ws || ws.readyState !== 1) return;
    const b = new Uint8Array(d.length);
    for (let i = 0; i < d.length; i++) b[i] = d.charCodeAt(i) & 0xff;
    ws.send(b);
  });
  term.onResize(({ cols, rows }) => send({ t: "resize", cols, rows }));
  const ro = new ResizeObserver(() => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => { try { fit.fit(); } catch { /* hidden */ } }, 60);
  });
  ro.observe(stage);

  ui.tool("Paste", "clipboard-paste", async () => {
    try { term.paste(await navigator.clipboard.readText()); } catch { toast("The browser blocked the clipboard. Try Ctrl+V in the terminal."); }
    term.focus();
  }, "Paste this computer's clipboard (Ctrl+Shift+V)");

  async function onControl(m) {
    switch (m.t) {
      case "status": ui.status(m.text); break;
      case "hostkey": {
        const ok = await ui.hostkey(m);
        send({ t: "hostkey", accept: ok });
        break;
      }
      case "prompt": {
        const v = await ui.prompt({ text: m.text, echo: m.echo, retry: m.retry });
        if (v === null) send({ t: "cancel" }); else send({ t: "answer", value: v });
        break;
      }
      case "ready": live = true; ui.connected(); term.focus(); break;
      case "exit":
        live = false;
        ui.ended(m.code === 0 ? "You signed out of the remote shell." : m.code !== undefined && m.code !== null ? `The remote shell ended with code ${m.code}.` : "The server closed the session.");
        break;
      case "error": { const was = live; live = false; ui.ended(m.text, !was); break; }
      default: break;
    }
  }

  return {
    size() { return { cols: term.cols, rows: term.rows }; },
    connect(ticket) {
      const proto = location.protocol === "https:" ? "wss:" : "ws:";
      ws = new WebSocket(`${proto}//${location.host}/api/remote/ssh?ticket=${encodeURIComponent(ticket)}`);
      ws.binaryType = "arraybuffer";
      ws.onmessage = (ev) => {
        if (typeof ev.data === "string") {
          try { onControl(JSON.parse(ev.data)); } catch { /* ignore */ }
        } else {
          term.write(new Uint8Array(ev.data));
        }
      };
      ws.onclose = () => {
        if (live) { live = false; ui.ended("The connection to the Sidecar closed."); }
        else ui.ended("", false);
      };
    },
    focus() { term.focus(); },
    close() {
      live = false;
      if (ws) { ws.onclose = null; ws.close(); }
      ro.disconnect();
      themeWatch.disconnect();
      media.removeEventListener("change", onMedia);
      clearTimeout(resizeTimer);
      term.dispose();
      styles.release();
    },
  };
}
