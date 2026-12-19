"use strict";
// Host connection page. Everything here runs in the host computer's own browser, so every
// action is one the host user starts and the browser approves. File names, clipboard text and
// links can come from anywhere, so the page only ever sets textContent, never innerHTML.

const $ = (id) => document.getElementById(id);
function el(tag, attrs = {}, ...children) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") n.className = v;
    else if (k.startsWith("on")) n.addEventListener(k.slice(2), v);
    else n.setAttribute(k, v);
  }
  for (const c of children) if (c != null) n.append(c);
  return n;
}
async function api(method, url, body) {
  const opts = { method, credentials: "same-origin", headers: {} };
  if (body !== undefined) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  const res = await fetch(url, opts);
  let data = null;
  try { data = await res.json(); } catch { /* empty or not JSON */ }
  if (!res.ok) throw new Error((data && data.error) || `Sidecar answered with an error (${res.status}).`);
  return data;
}
function say(id, text, cls = "") {
  const n = $(id);
  n.textContent = text;
  n.className = `msg ${cls}`;
}
function size(n) {
  if (n < 1000) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let i = -1;
  do { n /= 1000; i++; } while (n >= 1000 && i < units.length - 1);
  return `${n.toFixed(n < 10 ? 1 : 0)} ${units[i]}`;
}
function when(unix) {
  const d = new Date(unix * 1000);
  const sameDay = d.toDateString() === new Date().toDateString();
  return sameDay ? d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
                 : d.toLocaleDateString([], { month: "short", day: "numeric" });
}
function stamp() {
  const d = new Date(), p = (x) => String(x).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}.${p(d.getMinutes())}.${p(d.getSeconds())}`;
}
const fileUrl = (name) => `/api/host/files/${encodeURIComponent(name)}`;

// ---------------------------------------------------------------------------- connection
const STATE = {
  connected: ["ok"], link_down: ["warn"], no_driver: ["bad"], unplugged: ["warn"], no_gadget: ["muted"],
};
async function loadStatus() {
  try {
    const { link, via } = await api("GET", "/api/host/status");
    const sum = $("link-summary");
    sum.textContent = link.summary;
    sum.className = `meta ${(STATE[link.state] || [""])[0]}`;
    const dl = $("conn");
    dl.replaceChildren();
    const row = (k, v) => v && dl.append(el("dt", {}, k), el("dd", {}, v));
    row("USB link", link.summary);
    const host = link.host_leases.find((l) => l.hostname);
    row("This computer", host ? `${host.hostname} (${host.ip})` : link.host_leases[0]?.ip);
    row("Sidecar address", link.ipv4.join(", "));
    row("Opened as", via ? `${location.protocol}//${via}` : null);
    row("USB speed", link.udc?.speed);
  } catch (e) {
    $("link-summary").textContent = e.message;
  }
}
function showCapabilities() {
  const secure = window.isSecureContext;
  const caps = [
    ["Trusted secure connection", secure,
     secure ? null : "Clipboard and screen capture need a trusted HTTPS address."],
    ["Copy to this computer's clipboard", !!navigator.clipboard?.writeText],
    ["Paste from this computer's clipboard", !!navigator.clipboard?.readText,
     "You can still paste with Ctrl+V into the text box."],
    ["Screen capture", !!navigator.mediaDevices?.getDisplayMedia],
    ["Screen recording", typeof MediaRecorder !== "undefined" && !!navigator.mediaDevices?.getDisplayMedia],
    ["Folder upload", "webkitdirectory" in HTMLInputElement.prototype],
  ];
  const list = $("caps");
  list.replaceChildren(...caps.map(([label, ok, why]) =>
    el("li", {}, el("span", { class: ok ? "ok" : "bad" }, ok ? "✓ " : "✗ "), label,
       !ok && why ? el("span", { class: "meta" }, ` · ${why}`) : null)));
  $("cap-shot").disabled = !navigator.mediaDevices?.getDisplayMedia;
  $("cap-rec").disabled = !navigator.mediaDevices?.getDisplayMedia || typeof MediaRecorder === "undefined";
  $("clip-paste").hidden = !navigator.clipboard?.readText;
  $("pick-folder").hidden = !("webkitdirectory" in HTMLInputElement.prototype);
}

// ---------------------------------------------------------------------------- files
const PRINTABLE = /\.(pdf|png|jpe?g|gif|webp|txt|md|markdown|log|csv)$/i;
async function loadFiles() {
  const list = $("files");
  try {
    const { files, used_bytes, max_total_bytes } = await api("GET", "/api/host/files");
    $("files-usage").textContent = `${size(used_bytes)} of ${size(max_total_bytes)} used`;
    if (!files.length) {
      list.replaceChildren(el("li", { class: "empty" }, "No files yet. Add some from this computer above."));
      return;
    }
    list.replaceChildren(...files.map((f) => el("li", {},
      el("span", { class: "name", title: f.name }, f.name),
      el("span", { class: "actions" },
        el("span", { class: "meta" }, `${size(f.size)} · ${when(f.modified_unix)}`),
        el("a", { href: fileUrl(f.name), download: f.name, class: "btn" }, "Download"),
        PRINTABLE.test(f.name)
          ? el("button", { type: "button", onclick: () => printFile(f.name) }, "Print") : null,
        el("button", { type: "button", class: "quiet", "aria-label": `Delete ${f.name}`,
                       onclick: () => removeFile(f.name) }, "Delete")))));
  } catch (e) {
    list.replaceChildren(el("li", { class: "empty bad" }, e.message));
  }
}
function printFile(name) {
  // A new tab, so the host's own print dialog and printers do the work. PDFs open in the
  // browser's viewer, which has its own Print button.
  window.open(`/host/print?file=${encodeURIComponent(name)}`, "_blank", "noopener");
}
async function removeFile(name) {
  try { await api("DELETE", fileUrl(name)); } catch (e) { alertInline(e.message); }
  loadFiles();
}
function alertInline(text) {
  $("uploads").prepend(el("li", { class: "bad" }, text));
}

const queue = [];
let uploading = false;
function enqueue(files) {
  for (const f of files) {
    // Folder uploads keep their path in the name, since the transfer area is flat.
    const name = (f.webkitRelativePath || f.name).replaceAll("/", " - ");
    const bar = el("progress", { max: "1", value: "0" });
    const state = el("span", { class: "meta" }, "Waiting");
    const row = el("li", {}, el("span", { class: "name", title: name }, name), bar, state);
    $("uploads").append(row);
    queue.push({ file: f, name, bar, state, row });
  }
  if (!uploading) pump();
}
async function pump() {
  uploading = true;
  while (queue.length) {
    const job = queue.shift();
    try {
      const saved = await put(job);
      job.state.textContent = saved.name === job.name ? "Done" : `Saved as ${saved.name}`;
      job.state.className = "meta ok";
      setTimeout(() => job.row.remove(), 4000);
    } catch (e) {
      job.state.textContent = e.message;
      job.state.className = "meta bad";
    }
  }
  uploading = false;
  loadFiles();
}
function put({ file, name, bar, state }) {
  // XMLHttpRequest rather than fetch, for upload progress.
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", fileUrl(name));
    xhr.upload.onprogress = (e) => {
      if (e.lengthComputable) {
        bar.value = e.loaded / e.total;
        state.textContent = `${size(e.loaded)} of ${size(e.total)}`;
      }
    };
    xhr.onload = () => {
      let data = null;
      try { data = JSON.parse(xhr.responseText); } catch { /* not JSON */ }
      if (xhr.status >= 200 && xhr.status < 300) resolve(data);
      else reject(new Error((data && data.error) || `Upload failed (${xhr.status}).`));
    };
    xhr.onerror = () => reject(new Error("The connection to Sidecar dropped."));
    xhr.send(file);
  });
}
function setupDrop() {
  const drop = $("drop");
  $("pick-files").addEventListener("click", () => $("file-input").click());
  $("pick-folder").addEventListener("click", () => $("folder-input").click());
  for (const id of ["file-input", "folder-input"]) {
    $(id).addEventListener("change", (e) => { enqueue([...e.target.files]); e.target.value = ""; });
  }
  drop.addEventListener("dragover", (e) => { e.preventDefault(); drop.classList.add("over"); });
  drop.addEventListener("dragleave", () => drop.classList.remove("over"));
  drop.addEventListener("drop", (e) => {
    e.preventDefault();
    drop.classList.remove("over");
    const files = [...e.dataTransfer.files];
    if (files.length) enqueue(files);
  });
  // Paste an image or file anywhere on the page (outside the text box) to upload it.
  document.addEventListener("paste", (e) => {
    if (e.target === $("clip-text")) return;
    const files = [...(e.clipboardData?.files || [])];
    if (!files.length) return;
    e.preventDefault();
    enqueue(files.map((f) => f.name && f.name !== "image.png"
      ? f : new File([f], `Pasted ${stamp()}.${(f.type.split("/")[1] || "bin")}`, { type: f.type })));
  });
}

// ---------------------------------------------------------------------------- clipboard
async function loadClips() {
  const { clips } = await api("GET", "/api/host/clips").catch(() => ({ clips: [] }));
  $("clip-clear").hidden = !clips.length;
  $("clips").replaceChildren(...clips.map((c) => el("li", {},
    el("span", { class: "clip-text", title: c.text.slice(0, 500) }, c.text),
    el("span", { class: "actions" },
      el("button", { type: "button", onclick: (e) => copyOut(c.text, e.target) }, "Copy"),
      el("button", { type: "button", class: "quiet", "aria-label": "Remove snippet",
                     onclick: () => api("DELETE", `/api/host/clips/${c.id}`).then(loadClips) }, "Remove")))));
}
async function copyOut(text, btn) {
  try {
    await navigator.clipboard.writeText(text);
    btn.textContent = "Copied";
  } catch {
    // No clipboard API (insecure page or old browser): select the text for Ctrl+C instead.
    const box = $("clip-text");
    box.value = text;
    box.select();
    say("clip-msg", "Press Ctrl+C (or ⌘C) to copy the selected text.", "warn");
    return;
  }
  setTimeout(() => { btn.textContent = "Copy"; }, 1500);
}
async function saveClip(text) {
  try {
    await api("POST", "/api/host/clips", { text });
    say("clip-msg", "Saved to Sidecar.", "ok");
    $("clip-text").value = "";
  } catch (e) {
    say("clip-msg", e.message, "bad");
  }
}
function setupClipboard() {
  $("clip-save").addEventListener("click", () => saveClip($("clip-text").value));
  $("clip-paste").addEventListener("click", async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (!text) return say("clip-msg", "This computer's clipboard has no text.", "warn");
      saveClip(text);
    } catch {
      say("clip-msg", "The browser didn't allow reading the clipboard. Paste into the box instead.", "warn");
      $("clip-text").focus();
    }
  });
  $("clip-clear").addEventListener("click", () => api("DELETE", "/api/host/clips").then(loadClips));
}

// ---------------------------------------------------------------------------- screen capture
async function uploadBlob(blob, name) {
  enqueue([new File([blob], name, { type: blob.type })]);
}
async function screenshot() {
  let stream;
  try {
    stream = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: false });
  } catch {
    return say("cap-msg", "Screen sharing was cancelled.", "warn");
  }
  try {
    const video = el("video", { muted: "", playsinline: "" });
    video.srcObject = stream;
    await video.play();
    // Give the browser one frame to settle after its own sharing banner appears.
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    const canvas = el("canvas");
    canvas.width = video.videoWidth;
    canvas.height = video.videoHeight;
    canvas.getContext("2d").drawImage(video, 0, 0);
    const blob = await new Promise((r) => canvas.toBlob(r, "image/png"));
    const preview = $("cap-preview");
    if (preview.src) URL.revokeObjectURL(preview.src);
    preview.src = URL.createObjectURL(blob);
    preview.hidden = false;
    uploadBlob(blob, `Screenshot ${stamp()}.png`);
    say("cap-msg", "Screenshot saved to Transfer files.", "ok");
  } finally {
    stream.getTracks().forEach((t) => t.stop());
  }
}
let recorder = null;
async function toggleRecording() {
  if (recorder) { recorder.stop(); return; }
  let stream;
  try {
    stream = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: true });
  } catch {
    return say("cap-msg", "Screen sharing was cancelled.", "warn");
  }
  const type = ["video/webm;codecs=vp9", "video/webm", "video/mp4"].find((t) => MediaRecorder.isTypeSupported(t)) || "";
  const chunks = [];
  recorder = new MediaRecorder(stream, type ? { mimeType: type } : {});
  recorder.ondataavailable = (e) => e.data.size && chunks.push(e.data);
  recorder.onstop = () => {
    stream.getTracks().forEach((t) => t.stop());
    const mime = recorder.mimeType || "video/webm";
    const ext = mime.includes("mp4") ? "mp4" : "webm";
    uploadBlob(new Blob(chunks, { type: mime }), `Screen recording ${stamp()}.${ext}`);
    recorder = null;
    $("cap-rec").textContent = "Record the screen";
    $("cap-rec").classList.remove("primary");
    say("cap-msg", "Recording saved to Transfer files.", "ok");
  };
  // The browser's own "Stop sharing" button ends the track; finish the recording then too.
  stream.getVideoTracks()[0].addEventListener("ended", () => recorder && recorder.state !== "inactive" && recorder.stop());
  recorder.start(1000);
  $("cap-rec").textContent = "Stop recording";
  $("cap-rec").classList.add("primary");
  say("cap-msg", "Recording. Select Stop recording when you're done.", "warn");
}

// ---------------------------------------------------------------------------- links
async function loadLinks() {
  const { links } = await api("GET", "/api/host/links").catch(() => ({ links: [] }));
  $("links-card").hidden = !links.length;
  $("links").replaceChildren(...links.map((l) => {
    const done = () => api("DELETE", `/api/host/links/${l.id}`).then(loadLinks);
    // A real link the user clicks: no popup blocker, and the host user sees where it goes.
    const open = el("a", { href: l.url, target: "_blank", rel: "noopener noreferrer", class: "btn primary",
                           onclick: done }, "Open");
    return el("li", {},
      el("span", { class: "name" },
        el("span", { class: "link-host" }, l.host), el("span", { class: "meta" }, ` · from ${l.from}`),
        el("div", { class: "link-url" }, l.url)),
      el("span", { class: "actions" }, open,
        el("button", { type: "button", class: "quiet", onclick: done }, "Dismiss")));
  }));
}
function setupLinkTest() {
  $("test-send").addEventListener("click", async () => {
    try { await api("POST", "/api/host/links", { url: $("test-url").value, from: "Test" }); }
    catch (e) { alertInline(e.message); }
  });
}

// ---------------------------------------------------------------------------- LocalSend
let lsEnabled = false;
async function loadLocalSend() {
  let st;
  try { st = await api("GET", "/api/host/localsend"); } catch { return; }
  lsEnabled = st.enabled;
  const state = $("ls-state");
  if (!st.enabled) { state.textContent = "Off"; state.className = "meta"; }
  else if (st.listening) { state.textContent = `On, visible as “${st.alias}”`; state.className = "meta ok"; }
  else { state.textContent = "Starting…"; state.className = "meta warn"; }
  $("ls-toggle").textContent = st.enabled ? "Turn off" : "Turn on";
  $("ls-pin").disabled = st.enabled;
  if (st.last_error) say("ls-msg", st.last_error, "bad");
  else if (st.receiving) say("ls-msg", "Receiving files…", "warn");
  else if (st.enabled && st.pin_required) say("ls-msg", "Senders must enter the PIN.", "");
  else say("ls-msg", "");

  $("offers-card").hidden = !st.offers.length;
  $("offers").replaceChildren(...st.offers.map((o) => {
    const what = o.text ? "wants to send text"
      : `wants to send ${o.files.length === 1 ? "1 file" : `${o.files.length} files`} (${size(o.total_bytes)})`;
    const names = o.files.slice(0, 5).map((f) => f.name).join(", ") + (o.files.length > 5 ? ", …" : "");
    const decide = (accept) => api("POST", `/api/host/localsend/offers/${o.id}`, { accept })
      .catch((e) => say("ls-msg", e.message, "bad")).finally(loadLocalSend);
    return el("li", {},
      el("span", { class: "name" },
        el("span", { class: "link-host" }, o.from), el("span", {}, ` ${what}`),
        el("div", { class: "offer-files" }, o.text ? names.slice(0, 300) : names)),
      el("span", { class: "actions" },
        el("button", { type: "button", class: "primary", onclick: () => decide(true) }, "Accept"),
        el("button", { type: "button", class: "quiet", onclick: () => decide(false) }, "Decline")));
  }));
  if (st.offers.length && document.hidden && "Notification" in window && Notification.permission === "granted") {
    new Notification("Sidecar: incoming from LocalSend", { body: st.offers[0].from });
  }
}
function setupLocalSend() {
  $("ls-toggle").addEventListener("click", async () => {
    try {
      await api("PUT", "/api/host/localsend", { enabled: !lsEnabled, pin: $("ls-pin").value || null });
    } catch (e) { say("ls-msg", e.message, "bad"); }
    loadLocalSend();
  });
}

// ---------------------------------------------------------------------------- live updates
let goneTimer = null;
function hideEverything() {
  document.body.classList.add("is-gone");
  $("gone").hidden = false;
  for (const id of ["files", "clips", "links", "offers", "uploads", "conn"]) $(id).replaceChildren();
  $("clip-text").value = "";
  const preview = $("cap-preview");
  if (preview.src) { URL.revokeObjectURL(preview.src); preview.removeAttribute("src"); preview.hidden = true; }
}
function listen() {
  const es = new EventSource("/api/host/events");
  es.onmessage = (m) => {
    let ev;
    try { ev = JSON.parse(m.data); } catch { return; }
    if (ev.type === "open_link" || ev.type === "link_done") {
      loadLinks();
      if (ev.type === "open_link" && document.hidden && "Notification" in window && Notification.permission === "granted") {
        new Notification("Sidecar wants to open a page", { body: ev.host });
      }
    } else if (ev.type === "clips_changed") loadClips();
    else if (ev.type === "files_changed" && !uploading) loadFiles();
    else if (ev.type === "local_send_changed") loadLocalSend();
  };
  // EventSource reconnects by itself; refresh everything when it does.
  es.onopen = () => {
    clearTimeout(goneTimer);
    goneTimer = null;
    // Back after an unplug: the session was ended, so reload to sign in again.
    if (document.body.classList.contains("is-gone")) { location.reload(); return; }
    loadLinks(); loadClips(); loadFiles(); loadLocalSend();
  };
  // Lost contact for 5 seconds (cable pulled): hide everything on this borrowed screen.
  es.onerror = () => {
    if (!goneTimer) goneTimer = setTimeout(hideEverything, 5000);
  };
}

document.addEventListener("DOMContentLoaded", () => {
  showCapabilities();
  setupDrop();
  setupClipboard();
  setupLinkTest();
  setupLocalSend();
  $("cap-shot").addEventListener("click", screenshot);
  $("cap-rec").addEventListener("click", toggleRecording);
  $("conn-refresh").addEventListener("click", loadStatus);
  loadStatus();
  setInterval(loadStatus, 15000);
  listen();
});
