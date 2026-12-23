// The file viewer: a dialog over the Files page that shows one file at a time, with buttons
// for the ones before and after it. The browser does all the decoding, so what plays depends
// on the browser; a file it can't show offers a download instead.

import { api, ApiError, errorBox, h, icon, skeleton } from "./core.js";

// What the browser gets to see of a file, by its ending. Must match inline_type() on the
// server: only types that can't run script, so a file can never act as a page on Sidecar's
// address.
const FILE_TYPES = {
  pdf: "application/pdf", png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif",
  webp: "image/webp", avif: "image/avif", webm: "video/webm", mp4: "video/mp4", m4v: "video/mp4",
  mp3: "audio/mpeg", m4a: "audio/mp4", aac: "audio/aac", flac: "audio/flac",
  ogg: "audio/ogg", oga: "audio/ogg", opus: "audio/ogg", wav: "audio/wav",
  txt: "text/plain", md: "text/plain", markdown: "text/plain", log: "text/plain", csv: "text/plain",
};
// Read as plain text and put on the page as text, never as a page of its own.
const TEXT = new Set(["txt", "log", "csv", "tsv", "json", "xml", "yaml", "yml", "toml", "ini", "conf",
  "js", "ts", "py", "rs", "go", "c", "h", "cpp", "java", "sh", "html", "css"]);
const TEXT_BYTES = 500000;

export function fileExt(name) { const i = name.lastIndexOf("."); return i > 0 ? name.slice(i + 1).toLowerCase() : ""; }
/** The type a file may open as in a browser tab, or null. */
export function viewable(name) { return FILE_TYPES[fileExt(name)] || null; }
/** How the viewer shows a file, or null when it can't: "image", "audio", "video", "markdown" or "text". */
export function viewKind(name) {
  const ext = fileExt(name);
  if (ext === "md" || ext === "markdown") return "markdown";
  if (TEXT.has(ext)) return "text";
  const kind = (viewable(name) || "").split("/")[0];
  return ["image", "audio", "video"].includes(kind) ? kind : null;
}

/**
 * Opens the viewer on `items[index]`. Each item is a file from a place's list: `name` and `size`.
 * `source` reaches the content: `url(item, inline)` for files on Sidecar, or `file(item)` for
 * files the browser holds itself. `iconOf(item)` names its icon. Returns a function that closes it.
 */
export function openViewer(items, index, source, iconOf) {
  let release = null; // stops what's showing: playback, a download, a blob URL
  let turn = 0;

  const button = (name, label, onclick) =>
    h("button", { type: "button", class: "icon-only", title: label, "aria-label": label, onclick }, icon(name));
  const fileIcon = h("span", { class: "viewer-icon" });
  const title = h("h2", { class: "name", id: "viewer-title" });
  const place = h("span", { class: "meta" });
  const prev = button("arrow-left", "Previous file", () => show(index - 1));
  const next = button("arrow-right", "Next file", () => show(index + 1));
  const download = h("a", { class: "sc-btn sc-btn--icon", title: "Download", "aria-label": "Download", download: "" }, icon("download"));
  const stage = h("div", { class: "viewer-stage" });
  const dialog = h("dialog", { class: "sc-dialog sc-dialog--full viewer", "aria-labelledby": "viewer-title", tabindex: "-1" },
    h("div", { class: "viewer-head" }, fileIcon, title, place,
      h("div", { class: "viewer-tools" }, prev, next, source.url ? download : null, button("x", "Close", () => dialog.close()))),
    stage);

  function stop() {
    turn++;
    if (release) release();
    release = null;
    stage.replaceChildren();
  }

  function cannot(item, text) {
    stage.replaceChildren(h("div", { class: "file-empty" }, icon(iconOf(item), "sc-icon--lg"), h("p", {}, text),
      source.url ? h("a", { class: "sc-btn", href: source.url(item, false), download: "" }, icon("download"), "Download") : null));
  }

  /** An address the browser can load the file from. Blob addresses are given back by stop(). */
  async function address(item, mine) {
    if (source.url) return source.url(item, true);
    const blob = new Blob([await source.file(item)], { type: viewable(item.name) });
    if (mine !== turn) return null;
    const url = URL.createObjectURL(blob);
    release = () => URL.revokeObjectURL(url);
    return url;
  }

  /** The start of a text file, and whether there's more. */
  async function text(item, signal) {
    if (!item.size) return ["", false];
    const more = item.size > TEXT_BYTES;
    if (!source.url) return [await (await source.file(item)).slice(0, TEXT_BYTES).text(), more];
    const res = await fetch(source.url(item, false), { credentials: "same-origin", signal, headers: { Range: `bytes=0-${TEXT_BYTES - 1}` } });
    if (!res.ok) throw new ApiError(`Sidecar couldn't read “${item.name}” (${res.status}).`, res.status);
    return [await res.text(), more];
  }

  async function show(i) {
    stop();
    index = i;
    const mine = turn;
    const item = items[i];
    const kind = viewKind(item.name);
    fileIcon.replaceChildren(icon(iconOf(item)));
    title.textContent = item.name;
    title.title = item.name;
    place.textContent = items.length > 1 ? `${i + 1} of ${items.length}` : "";
    // A disabled button drops the focus, and the arrow keys with it.
    if (i === 0 || i === items.length - 1) dialog.focus();
    prev.disabled = i === 0;
    next.disabled = i === items.length - 1;
    if (source.url) download.href = source.url(item, false);
    stage.dataset.kind = kind;
    try {
      if (kind === "text" || kind === "markdown") {
        stage.replaceChildren(skeleton(6));
        const stopping = new AbortController();
        release = () => stopping.abort();
        const [content, more] = await text(item, stopping.signal);
        const html = kind === "markdown" && content.trim() ? (await api("POST", "/api/markdown", { text: content }, stopping.signal)).html : null;
        if (mine !== turn) return;
        const box = h("div", { class: html === null ? "viewer-text" : "prose", tabindex: "0", role: "region", "aria-label": item.name });
        if (html === null) box.textContent = content || "This file is empty.";
        else box.innerHTML = html; // sanitised by the server
        stage.replaceChildren(...[more ? h("p", { class: "sc-callout sc-callout--gray" }, icon("info"), "This is a long file. Only the start is shown; download it to read the rest.") : null, box].filter(Boolean));
        return;
      }
      const url = await address(item, mine);
      if (mine !== turn) return;
      const failed = () => { if (mine === turn) cannot(item, "This browser can't show this file. It may be damaged, or in a format the browser doesn't know."); };
      if (kind === "image") {
        const img = h("img", { alt: item.name });
        img.onerror = failed;
        img.src = url;
        stage.replaceChildren(img);
        return;
      }
      const media = h(kind, { controls: true, autoplay: true, playsinline: true, "aria-label": item.name });
      media.onerror = failed;
      const revoke = release;
      // Taking the source away ends the request; removing the element alone may not.
      release = () => { media.onerror = null; media.pause(); media.removeAttribute("src"); media.load(); if (revoke) revoke(); };
      media.src = url;
      stage.replaceChildren(...(kind === "audio" ? [icon(iconOf(item), "viewer-art"), media] : [media]));
    } catch (e) {
      if (mine === turn) stage.replaceChildren(errorBox(e));
    }
  }

  dialog.addEventListener("keydown", (ev) => {
    // In a player the arrows skip through it.
    if (ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.target.closest("audio, video")) return;
    if (ev.key === "ArrowLeft" && index > 0) { ev.preventDefault(); show(index - 1); }
    if (ev.key === "ArrowRight" && index < items.length - 1) { ev.preventDefault(); show(index + 1); }
  });
  dialog.addEventListener("click", (ev) => { if (ev.target === dialog) dialog.close(); });
  dialog.addEventListener("close", () => { stop(); dialog.remove(); });
  document.body.append(dialog);
  dialog.showModal();
  dialog.focus();
  show(index);
  return () => { if (dialog.open) dialog.close(); };
}
