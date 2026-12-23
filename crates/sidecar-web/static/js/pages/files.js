// Files page: encrypted Sidecar files, the transfer area, USB drives and host folders.

import { $, api, ApiError, errorBox, h, icon, skeleton, toast } from "../core.js";
import { vault, vaultGate } from "../vault.js";
import { fact, fold, sections } from "../ui.js";
import { addons, isInstalled } from "../addons.js";
import { KINDS, sync } from "../sync.js";
import { fileExt, openViewer, viewable, viewKind } from "../viewer.js";

//
// Three columns. The left and right ones each show one place; the middle one is always the
// transfer area, so files can wait there on their way between any two places. The places:
// - "Sidecar": the owner's files, encrypted in the vault (/api/files).
// - "Transfer area": the plain, flat folder the /host/ page and LocalSend use (/api/host/files).
// - "USB drives": drives plugged into the Pi (/api/drives). The top level lists the drives;
//   clicking one opens it, and Eject closes it.
// - One place per add-on folder, such as Music (/api/addons/<id>/folders/<name>): encrypted,
//   and readable by that add-on.
// - "Synced": folders kept the same on a home server or in a cloud (docs/sync.md). Encrypted
//   here; the top level lists the connections, which the Sync page makes. The files go through
//   the same API as add-on folders, with "sync" as the add-on.
// - "This computer": a folder on the host, reached only through the browser. Where the
//   browser has folder access (Chrome, Edge), the pane can browse and save into the folder
//   the owner picks, after the browser asks them. Elsewhere it shows files they pick, and
//   files copied to it are downloaded. Nothing is installed on the host either way.
// Copy sends the selection to the folder open in another column.

const EXT_ICONS = {
  "file-music": ["mp3", "m4a", "aac", "flac", "ogg", "opus", "wav"],
  "file-video": ["mov", "mkv", "avi", "m4v"],
  "file-image": ["svg", "heic", "avif", "bmp", "tif", "tiff"],
  "file-archive": ["zip", "tar", "gz", "tgz", "xz", "bz2", "zst", "7z", "rar"],
  "file-spreadsheet": ["csv", "tsv", "xlsx", "xls", "ods"],
  "file-code": ["js", "ts", "py", "rs", "go", "c", "h", "cpp", "java", "sh", "html", "css", "json", "xml", "yaml", "yml", "toml"],
  "file-text": ["doc", "docx", "odt", "rtf"],
  "file-key": ["pem", "key", "crt", "gpg", "asc", "kdbx"],
};
function fileIcon(e) {
  if (e.kind === "folder") return e.icon || "folder";
  const ext = fileExt(e.name);
  for (const [name, exts] of Object.entries(EXT_ICONS)) if (exts.includes(ext)) return name;
  const t = viewable(e.name) || "";
  return t.startsWith("image/") ? "file-image" : t.startsWith("video/") ? "file-video" : t.startsWith("text/") || t === "application/pdf" ? "file-text" : "file";
}
function fmtSize(n) {
  if (n === null || n === undefined) return "";
  if (n < 1000) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n, i = -1;
  do { v /= 1000; i++; } while (v >= 1000 && i < units.length - 1);
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`;
}
function fmtDate(ms) {
  if (!ms) return "";
  const d = new Date(ms);
  const sameYear = d.getFullYear() === new Date().getFullYear();
  return d.toLocaleDateString(undefined, sameYear ? { month: "short", day: "numeric" } : { year: "numeric", month: "short", day: "numeric" }) +
    (Date.now() - ms < 86400000 ? ` ${d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}` : "");
}

/** Starts a download of a same-origin URL without leaving the page. */
function downloadUrl(url) {
  const a = h("a", { href: url, download: "", hidden: true });
  document.body.append(a);
  a.click();
  a.remove();
}

/** PUT a file with upload progress (fetch can't report it). */
function putFile(url, file, onProgress, signal) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", url);
    xhr.upload.onprogress = (e) => { if (e.lengthComputable && onProgress) onProgress(e.loaded / e.total); };
    xhr.onload = () => {
      let data = null;
      try { data = JSON.parse(xhr.responseText); } catch { /* not JSON */ }
      if (xhr.status >= 200 && xhr.status < 300) return resolve(data);
      if (data && data.code === "vault_locked") vault.set("locked");
      reject(new ApiError((data && data.error) || `The upload failed (${xhr.status}).`, xhr.status, data));
    };
    xhr.onerror = () => reject(new ApiError("The connection to Sidecar dropped.", 0));
    xhr.onabort = () => reject(new ApiError("Stopped.", 0, { code: "aborted" }));
    if (signal) signal.addEventListener("abort", () => xhr.abort(), { once: true });
    xhr.send(file);
  });
}

// ---- remembered host folder (IndexedDB holds the handle; the browser asks again on use)

const hostMemory = {
  db() {
    return new Promise((resolve, reject) => {
      const r = indexedDB.open("sidecar-files", 1);
      r.onupgradeneeded = () => r.result.createObjectStore("handles");
      r.onsuccess = () => resolve(r.result);
      r.onerror = () => reject(r.error);
    });
  },
  async get() {
    try {
      const db = await this.db();
      return await new Promise((resolve) => {
        const q = db.transaction("handles").objectStore("handles").get("host");
        q.onsuccess = () => resolve(q.result || null);
        q.onerror = () => resolve(null);
      });
    } catch { return null; }
  },
  async set(handle) {
    try {
      const db = await this.db();
      db.transaction("handles", "readwrite").objectStore("handles").put(handle, "host");
    } catch { /* private window: just don't remember */ }
  },
};

// ---- places: each one lists, and some can write. Folder refs are opaque to the pane.

const hasFolderAccess = typeof window.showDirectoryPicker === "function";

function vaultPlace() {
  return {
    id: "vault", label: "Sidecar", icon: "hard-drive", needsVault: true, canMkdir: true, canRename: true, canUpload: true, canMove: true,
    root: null,
    async list(folder) {
      const r = await api("GET", `/api/files${folder ? `?folder=${encodeURIComponent(folder)}` : ""}`);
      return {
        path: r.path.map((e) => ({ ref: e.id, name: e.name })),
        entries: r.entries.map((e) => ({ ref: e.id, key: e.id, name: e.name, kind: e.kind, size: e.kind === "file" ? e.size : null, modified: e.modified })),
        footer: `${fmtSize(r.used_bytes)} used${r.free_bytes !== null && r.free_bytes !== undefined ? ` · ${fmtSize(r.free_bytes)} free` : ""} · encrypted`,
      };
    },
    url(e, inline) { return `/api/files/${encodeURIComponent(e.ref)}/content${inline ? "?inline=1" : ""}`; },
    async mkdir(folder, name, renameIfTaken) {
      const e = await api("POST", "/api/files/folders", { parent: folder, name, rename_if_taken: !!renameIfTaken });
      return e.id;
    },
    async rename(e, name) { await api("PATCH", `/api/files/${encodeURIComponent(e.ref)}`, { name }); },
    async move(e, folder) { await api("PATCH", `/api/files/${encodeURIComponent(e.ref)}`, { parent: folder }); },
    async remove(e) { await api("DELETE", `/api/files/${encodeURIComponent(e.ref)}`); },
    upload(folder, name, file, onProgress, signal) {
      const q = new URLSearchParams({ name });
      if (folder) q.set("parent", folder);
      return putFile(`/api/files/upload?${q}`, file, onProgress, signal);
    },
  };
}

function transferPlace() {
  const url = (name) => `/api/host/files/${encodeURIComponent(name)}`;
  return {
    id: "transfer", label: "Transfer area", icon: "inbox", canUpload: true, flat: true,
    root: null,
    async list() {
      const r = await api("GET", "/api/host/files");
      return {
        path: [],
        entries: r.files.map((f) => ({ ref: f.name, key: f.name, name: f.name, kind: "file", size: f.size, modified: f.modified_unix * 1000 })),
        footer: `${fmtSize(r.used_bytes)} of ${fmtSize(r.max_total_bytes)} used`,
      };
    },
    url(e, inline) { return url(e.name) + (inline ? "?inline=true" : ""); },
    async remove(e) { await api("DELETE", url(e.name)); },
    upload(_folder, name, file, onProgress, signal) { return putFile(url(name), file, onProgress, signal); },
  };
}

/** Drives plugged into the Pi. Refs are paths that start with the drive's id: "sda1/Photos". */
function usbPlace() {
  const names = new Map(); // drive id -> what to call it, from the last look at the drives
  const split = (ref) => { const i = ref.indexOf("/"); return i < 0 ? [ref, ""] : [ref.slice(0, i), ref.slice(i + 1)]; };
  const url = (ref, what, extra) => {
    const [id, path] = split(ref);
    return `/api/drives/${encodeURIComponent(id)}/${what}?${new URLSearchParams({ path, ...extra })}`;
  };
  const drive = (id, what) => `/api/drives/${encodeURIComponent(id)}/${what}`;
  const removeItem = (e) => api("DELETE", url(e.ref, "item"));
  const place = {
    id: "usb", label: "USB drives", icon: "usb", needsVault: true,
    root: null,
    /** Nothing can be written to the list of drives, or to a drive that's write-protected. */
    setWritable(yes) {
      place.readOnly = !yes;
      place.canMkdir = place.canRename = place.canUpload = yes;
      place.remove = yes ? removeItem : undefined;
    },
    async drives() {
      const { drives } = await api("GET", "/api/drives");
      return drives.map((d) => {
        const name = d.label || d.model || "USB drive";
        names.set(d.id, name);
        return { ref: d.id, key: d.id, name, kind: "drive", size: d.size_bytes, state: d.state,
          note: d.state === "encrypted" ? "Encrypted" : d.state === "unsupported" ? `Can't read ${d.filesystem}` : d.label && d.model ? d.model : "" };
      });
    },
    async list(folder) {
      if (!folder) {
        place.setWritable(false);
        return { path: [], entries: await place.drives(), footer: "" };
      }
      const r = await api("GET", url(folder, "files"));
      place.setWritable(r.writable);
      const parts = folder.split("/");
      const left = [
        r.hidden ? `${r.hidden} hidden item${r.hidden === 1 ? "" : "s"} not shown` : null,
        r.more ? `${r.more} more items not shown` : null].filter(Boolean);
      return {
        path: parts.map((name, i) => ({ ref: parts.slice(0, i + 1).join("/"), name: i ? name : names.get(name) || "USB drive" })),
        entries: r.entries.map((e) => ({ ref: `${folder}/${e.name}`, key: e.name, name: e.name, kind: e.kind, size: e.kind === "file" ? e.size : null, modified: e.modified })),
        footer: [r.writable ? "Eject before unplugging" : "Read-only: write-protected, or Windows didn't shut it down fully",
          r.writable && r.free_bytes !== null ? `${fmtSize(r.free_bytes)} free` : null, "not encrypted", ...left].filter(Boolean).join(" · "),
      };
    },
    async open(id) { await api("POST", drive(id, "open")); },
    async eject(id) { await api("POST", drive(id, "eject")); },
    nameOf(id) { return names.get(id) || "the USB drive"; },
    async mkdir(folder, name, renameIfTaken) {
      const [id, path] = split(folder);
      const r = await api("POST", drive(id, "folders"), { path, name, rename_if_taken: !!renameIfTaken });
      return `${id}/${r.path}`;
    },
    async rename(e, name) {
      const [id, path] = split(e.ref);
      await api("PATCH", drive(id, "item"), { path, name });
    },
    upload(folder, name, file, onProgress, signal) { return putFile(url(folder, "files", { name }), file, onProgress, signal); },
    up(folder) { const i = folder.lastIndexOf("/"); return i < 0 ? null : folder.slice(0, i); },
    url(e, inline) { return url(e.ref, "content", inline ? { inline: "1" } : {}); },
    /** Copies a file off the drive, or from one folder on a drive to another. */
    copyTo(dst, folder, e, onProgress, signal) {
      const [id, path] = split(e.ref);
      const body = { path, to: dst.id, parent: folder };
      if (dst.id === "usb") {
        const [other, parent] = split(folder);
        Object.assign(body, { to: "drive", drive: other, parent });
      }
      return watched(e, onProgress, api("POST", drive(id, "copy"), body, signal));
    },
    /** Copies a file from Sidecar or the transfer area onto the drive. */
    copyFrom(src, folder, e, onProgress, signal) {
      const [id, path] = split(folder);
      return watched(e, onProgress, api("POST", drive(id, "copy-in"), { from: src.id, item: e.ref, path }, signal));
    },
  };
  /** Copies on the Sidecar itself don't go through the browser, so ask how far they are. */
  async function watched(e, onProgress, copying) {
    const timer = setInterval(() => {
      api("GET", "/api/drives/copied").then((r) => { if (e.size) onProgress(Math.min(1, r.bytes / e.size)); }).catch(() => {});
    }, 1000);
    try { await copying; } finally { clearInterval(timer); }
  }
  place.setWritable(false);
  return place;
}

/** Folders that sync with somewhere else. Refs are paths that start with the connection: "Home/Trip". */
function syncedPlace() {
  const split = (ref) => { const i = ref.indexOf("/"); return i < 0 ? [ref, ""] : [ref.slice(0, i), ref.slice(i + 1)]; };
  const base = (name) => `/api/addons/sync/folders/${encodeURIComponent(name)}`;
  const url = (ref, what = "", extra = {}) => { const [name, path] = split(ref); return `${base(name)}${what}?${new URLSearchParams({ path, ...extra })}`; };
  const removeItem = (e) => api("DELETE", url(e.ref));
  const NOW = { syncing: "syncing now", offline: "can't reach the other end", held: "needs your answer on the Sync page", unsure: "needs your answer on the Sync page", failed: "not syncing, see the Sync page" };
  const place = {
    id: "synced", addon: true, needsVault: true, label: "Synced", icon: "folder-sync", root: "",
    /** The top level only lists the connections. */
    setWritable(yes) {
      place.readOnly = !yes;
      place.canMkdir = place.canUpload = yes;
      place.remove = yes ? removeItem : undefined;
    },
    up(folder) { return folder.split("/").slice(0, -1).join("/"); },
    async list(folder) {
      if (!folder) {
        place.setWritable(false);
        await sync.refresh();
        if (sync.error) throw sync.error;
        const { connections = [], leftovers = [], open } = sync.status || {};
        return {
          path: [],
          entries: [...connections.map((c) => ({ ref: c.name, key: c.name, name: c.name, kind: "folder", icon: KINDS[c.kind].icon, size: null, modified: c.last_ok ? c.last_ok * 1000 : null })),
            ...leftovers.map((n) => ({ ref: n, key: n, name: n, kind: "folder", size: null, modified: null }))],
          footer: open ? "Each folder syncs with one place · set them up on the Sync page" : "Opening…",
        };
      }
      const [name] = split(folder);
      const r = await api("GET", url(folder));
      place.setWritable(true);
      const parts = folder.split("/");
      const c = sync.status && sync.status.connections.find((x) => x.name === name);
      return {
        path: parts.map((n, i) => ({ ref: parts.slice(0, i + 1).join("/"), name: n })),
        entries: r.entries.map((e) => ({ ...e, ref: `${folder}/${e.name}`, key: e.name })),
        footer: [r.free_bytes !== null ? `${fmtSize(r.free_bytes)} free` : null, "encrypted here",
          c ? `syncs with ${c.place}${NOW[c.state] ? `, ${NOW[c.state]}` : ""}` : "no longer syncs"].filter(Boolean).join(" · "),
      };
    },
    url(e, inline) { return url(e.ref, "/content", inline ? { inline: "1" } : {}); },
    async mkdir(folder, name, renameIfTaken) {
      const [top, path] = split(folder);
      const e = await api("POST", `${base(top)}/mkdir`, { path, name, rename_if_taken: !!renameIfTaken });
      return `${folder}/${e.name}`;
    },
    upload(folder, name, file, onProgress, signal) { return putFile(url(folder, "/upload", { name }), file, onProgress, signal); },
    async copyIn(from, item, folder) { const [top, path] = split(folder); await api("POST", `${base(top)}/copy-in`, { from, item, path }); },
    async copyOut(to, ref, parent) { const [top, path] = split(ref); await api("POST", `${base(top)}/copy-out`, { to, path, parent }); },
  };
  place.setWritable(false);
  return place;
}

/** A folder the owner fills for an add-on. Folder refs are paths below it, "" for the top. */
function addonPlace(a, name) {
  const base = `/api/addons/${a.id}/folders/${encodeURIComponent(name)}`;
  const at = (path) => `path=${encodeURIComponent(path)}`;
  const join = (folder, n) => (folder ? `${folder}/${n}` : n);
  return {
    id: `addon:${a.id}:${name}`, addon: true, needsVault: true, label: name, icon: a.icon, canMkdir: true, canUpload: true,
    root: "",
    up(folder) { return folder.split("/").slice(0, -1).join("/"); },
    async list(folder) {
      const r = await api("GET", `${base}?${at(folder)}`);
      const parts = folder ? folder.split("/") : [];
      return {
        path: parts.map((n, i) => ({ ref: parts.slice(0, i + 1).join("/"), name: n })),
        entries: r.entries.map((e) => ({ ...e, ref: join(folder, e.name), key: e.name })),
        footer: `${r.free_bytes !== null ? `${fmtSize(r.free_bytes)} free · ` : ""}encrypted · ${a.name} can read what's here`,
      };
    },
    url(e, inline) { return `${base}/content?${at(e.ref)}${inline ? "&inline=1" : ""}`; },
    async mkdir(folder, n, renameIfTaken) {
      const e = await api("POST", `${base}/mkdir`, { path: folder, name: n, rename_if_taken: !!renameIfTaken });
      return join(folder, e.name);
    },
    async remove(e) { await api("DELETE", `${base}?${at(e.ref)}`); },
    upload(folder, n, file, onProgress, signal) {
      return putFile(`${base}/upload?${at(folder)}&name=${encodeURIComponent(n)}`, file, onProgress, signal);
    },
    /** Copies that stay on the Sidecar; `place` is "vault" or "transfer". */
    async copyIn(place, item, folder) { await api("POST", `${base}/copy-in`, { from: place, item, path: folder }); },
    async copyOut(place, path, parent) { await api("POST", `${base}/copy-out`, { to: place, path, parent }); },
  };
}

/** A host folder through the File System Access API (Chrome, Edge). Refs are handles. */
function hostPlace(rootHandle) {
  async function freeName(dir, name, isDir) {
    const exists = async (n) => {
      try { await (isDir ? dir.getDirectoryHandle(n) : dir.getFileHandle(n)); return true; }
      catch { return false; }
    };
    if (!(await exists(name))) return name;
    const i = name.lastIndexOf(".");
    const [stem, ext] = !isDir && i > 0 ? [name.slice(0, i), name.slice(i)] : [name, ""];
    for (let n = 1; n < 1000; n++) {
      const c = `${stem} (${n})${ext}`;
      if (!(await exists(c))) return c;
    }
    throw new Error(`Too many copies of “${name}”.`);
  }
  return {
    id: "host", label: "This computer", icon: "laptop", canMkdir: true, canRename: false, writable: true,
    root: rootHandle, rootName: rootHandle.name,
    async list(dir, parents) {
      const entries = [];
      for await (const [name, handle] of dir.entries()) {
        if (handle.kind === "directory") {
          entries.push({ ref: handle, key: `d:${name}`, name, kind: "folder", size: null, modified: null, parent: dir });
        } else {
          let size = null, modified = null;
          try { const f = await handle.getFile(); size = f.size; modified = f.lastModified; } catch { /* locked or gone */ }
          entries.push({ ref: handle, key: `f:${name}`, name, kind: "file", size, modified, parent: dir });
        }
      }
      entries.sort((a, b) => (a.kind !== b.kind ? (a.kind === "folder" ? -1 : 1) : a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true })));
      return { path: parents.map((d) => ({ ref: d, name: d.name })), entries, footer: "On this computer · Sidecar sees only this folder, and only while this page is open" };
    },
    async file(e) { return e.ref.getFile(); },
    async view(e) {
      const type = viewable(e.name);
      const f = await e.ref.getFile();
      const url = URL.createObjectURL(new Blob([f], { type }));
      window.open(url, "_blank", "noopener");
      setTimeout(() => URL.revokeObjectURL(url), 60000);
    },
    async mkdir(dir, name, renameIfTaken) {
      if (!renameIfTaken) {
        try { await dir.getDirectoryHandle(name); throw new ApiError(`There's already something called “${name}” in that folder.`, 409); }
        catch (e) { if (e instanceof ApiError) throw e; }
      }
      return dir.getDirectoryHandle(await freeName(dir, name, true), { create: true });
    },
    async remove(e) { await e.parent.removeEntry(e.name, { recursive: true }); },
    /** Saves a download (a fetch Response) into `dir` under a free name. */
    async save(dir, name, res, onProgress, signal) {
      const fh = await dir.getFileHandle(await freeName(dir, name, false), { create: true });
      const w = await fh.createWritable();
      const total = Number(res.headers.get("content-length")) || 0;
      let done = 0;
      const counter = new TransformStream({ transform(chunk, ctl) { done += chunk.byteLength; if (total && onProgress) onProgress(done / total); ctl.enqueue(chunk); } });
      try {
        await res.body.pipeThrough(counter).pipeTo(w, { signal });
      } catch (e) {
        try { await dir.removeEntry(fh.name); } catch { /* already gone */ }
        throw signal && signal.aborted ? new ApiError("Stopped.", 0, { code: "aborted" }) : e;
      }
    },
  };
}

/** Files the owner picked in a browser without folder access. Read-only; saving downloads. */
function pickedPlace(files) {
  // Folder picks carry their path in webkitRelativePath: build a tree from it.
  let root = { name: "Picked files", dirs: new Map(), files: [] };
  for (const f of files) {
    const parts = (f.webkitRelativePath || f.name).split("/");
    let node = root;
    for (const p of parts.slice(0, -1)) {
      if (!node.dirs.has(p)) node.dirs.set(p, { name: p, dirs: new Map(), files: [] });
      node = node.dirs.get(p);
    }
    node.files.push(f);
  }
  // A picked folder: show its contents, under its own name.
  if (!root.files.length && root.dirs.size === 1) root = [...root.dirs.values()][0];
  return {
    id: "host", label: "This computer", icon: "laptop", picked: true,
    root, rootName: root.name,
    async list(node, parents) {
      const entries = [
        ...[...node.dirs.values()].map((d) => ({ ref: d, key: `d:${d.name}`, name: d.name, kind: "folder", size: null, modified: null })),
        ...node.files.map((f, i) => ({ ref: f, key: `f:${i}:${f.name}`, name: f.name, kind: "file", size: f.size, modified: f.lastModified })),
      ].sort((a, b) => (a.kind !== b.kind ? (a.kind === "folder" ? -1 : 1) : a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true })));
      return { path: parents.map((d) => ({ ref: d, name: d.name })), entries, footer: "Files you picked · copies to this side are downloaded" };
    },
    async file(e) { return e.ref; },
    async view(e) {
      const url = URL.createObjectURL(new Blob([e.ref], { type: viewable(e.name) }));
      window.open(url, "_blank", "noopener");
      setTimeout(() => URL.revokeObjectURL(url), 60000);
    },
  };
}

/** The host before a folder is chosen. It can still receive copies (as downloads). */
function hostNothingPlace() {
  return { id: "host", label: "This computer", icon: "laptop", empty: true, root: null, async list() { return { path: [], entries: [] }; } };
}

// ---- the page

export function renderFiles(main, wanted) {
  const status = h("div", { class: "files-progress", hidden: true, role: "status", "aria-live": "polite" });
  // #/files/music/Music opens the Music add-on's folder on the left, #/files/sync/Home a synced one.
  const [wantedId, wantedFolder] = (wanted || "").split("/").map(decodeURIComponent);
  const left = filePane(!wantedFolder ? "vault" : wantedId === "sync" ? "synced" : `addon:${wantedId}:${wantedFolder}`, false, wantedId === "sync" ? wantedFolder : null);
  const middle = filePane("transfer", true);
  const right = filePane("host");
  const panes = [left, middle, right];
  const refreshOthers = (pane) => panes.forEach((o) => { if (o !== pane && o.place && o.place.id === pane.place.id) o.refresh(); });
  const info = fold("files-about", "shield-check", "How Sidecar keeps your files",
    h("dl", { class: "facts" },
      fact("hard-drive", "Sidecar", "Encrypted with your vault key, names included. Locking the vault hides them."),
      fact("inbox", "Transfer area", "The middle column: a plain drop box shared with the This computer page and LocalSend. Not encrypted, so move files to Sidecar to keep them."),
      fact("usb", "USB drives", "Drives plugged into Sidecar's own USB ports. Not encrypted by Sidecar. Eject a drive before you unplug it. FAT, exFAT, NTFS and Linux (ext4) drives work."),
      fact("folder-sync", "Synced", "Folders that are kept the same on your home server or in your cloud, set up on the Sync page. Encrypted on the Sidecar, and not at the other end unless you chose that."),
      fact("blocks", "Add-on folders", "Folders such as Music, shown once that add-on is installed. Encrypted, and the add-on can read what you put there but not change it."),
      fact("laptop", "This computer",
        hasFolderAccess
          ? "Your browser asks before Sidecar can see a folder here, and Sidecar sees only that folder, only while this page is open."
          : "This browser can't open folders for Sidecar. Pick files or a folder to copy them in; copies to this computer go to your Downloads folder. Chrome and Edge can open folders.")));
  const card = h("section", { class: "card files-card", "aria-label": "Files" },
    h("div", { class: "file-panes" }, panes.map((p) => p.el)), status, info);
  main.append(h("div", { class: "page page--wide" },
    h("div", { class: "page-head" }, h("div", {}, h("h1", {}, icon("folder", "sc-icon--md"), "Files"),
      h("p", { class: "muted" }, "Pick files on the left or right. Copy them straight across, or leave them in the transfer area in between."))),
    sections(card)));

  // The open viewer, if any. It goes when the vault locks, along with what it shows.
  let closeViewer = () => {};
  let viewerNeedsVault = false;
  const onLock = () => { if (viewerNeedsVault && vault.state !== "unlocked") closeViewer(); };
  vault.listeners.add(onLock);

  // One copy at a time; the progress strip below the columns shows it.
  let job = null;
  function progress(text, frac) {
    status.hidden = false;
    const bar = h("div", { class: "files-bar" }, h("span", { style: undefined }));
    bar.firstChild.style.width = `${Math.round((frac || 0) * 100)}%`;
    status.replaceChildren(h("span", { class: "files-progress-text" }, text), bar,
      h("button", { type: "button", class: "ghost small", onclick: () => job && job.abort() }, icon("x"), "Stop"));
  }
  function done(msg) { status.hidden = true; status.replaceChildren(); if (msg) toast(msg); }

  async function run(label, fn) {
    if (job) { toast("Wait for the copy in progress to finish."); return; }
    job = new AbortController();
    try { await fn(job.signal); }
    catch (e) { if (!(e.body && e.body.code === "aborted")) toast(e.message || String(e)); else toast("Stopped."); }
    finally { job = null; done(); panes.forEach((p) => p.refresh()); }
  }

  /** Copy (or move, within Sidecar) the selection of `from` into the folder open in `to`. */
  function copy(from, to, items) {
    return run("copy", async (signal) => {
      const src = from.place, dst = to.place;
      if (src.id === dst.id && (src.id === "usb" || src.id === "synced") && items.some((e) => e.kind === "folder" && `${to.folder}/`.startsWith(`${e.ref}/`))) {
        throw new ApiError("A folder can't be copied into itself.", 0);
      }
      let n = 0, skipped = 0;
      const total = items.length;
      async function one(item, folder) {
        if (signal.aborted) throw new ApiError("Stopped.", 0, { code: "aborted" });
        if (item.kind === "folder") {
          if (!dst.canMkdir || src.flat) { skipped++; return; }
          const sub = await dst.mkdir(folder, item.name, true);
          const parents = [];
          const { entries } = await src.list(item.ref, parents);
          for (const c of entries) await one(c, sub);
          return;
        }
        n++;
        const tick = (f) => progress(total > 1 || item !== items[0] ? `Copying ${item.name} (file ${n})` : `Copying ${item.name}`, f);
        tick(0);
        if (src.id === "transfer" && dst.id === "vault") {
          await api("POST", "/api/files/from-transfer", { name: item.name, parent: folder });
        } else if (src.id === "vault" && dst.id === "transfer") {
          await api("POST", `/api/files/${encodeURIComponent(item.ref)}/to-transfer`);
        } else if ((src.id === "usb" && dst.addon) || (src.addon && (dst.addon || dst.id === "usb"))) {
          // The Sidecar has no direct copy between these two, so it passes through the browser.
          const res = await fetch(src.url(item, false), { credentials: "same-origin", signal });
          if (!res.ok) throw new ApiError(`Sidecar couldn't read “${item.name}” (${res.status}).`, res.status);
          await dst.upload(folder, item.name, await res.blob(), tick, signal);
        } else if (src.id === "usb" && dst.id !== "host") {
          await src.copyTo(dst, folder, item, tick, signal);
        } else if (dst.id === "usb" && src.id !== "host") {
          await dst.copyFrom(src, folder, item, tick, signal);
        } else if (dst.addon && (src.id === "vault" || src.id === "transfer")) {
          await dst.copyIn(src.id, item.ref, folder);
        } else if (src.addon && (dst.id === "vault" || dst.id === "transfer")) {
          await src.copyOut(dst.id, item.ref, folder);
        } else if (dst.id === "host" && !dst.writable) {
          downloadUrl(src.url(item, false));
        } else if (dst.id === "host") {
          const res = await fetch(src.url(item, false), { credentials: "same-origin", signal });
          if (!res.ok) throw new ApiError(`Sidecar couldn't read “${item.name}” (${res.status}).`, res.status);
          await dst.save(folder, item.name, res, tick, signal);
        } else if (src.id === "host") {
          await dst.upload(folder, item.name, await src.file(item), tick, signal);
        } else {
          throw new ApiError("Copying between these two places isn't possible.", 0);
        }
      }
      for (const item of items) await one(item, to.folder);
      const where = dst.id === "host" && !dst.writable ? "your Downloads folder" : to.where();
      done(`Copied ${n} file${n === 1 ? "" : "s"} to ${where}.${skipped ? ` ${skipped} folder${skipped === 1 ? "" : "s"} skipped: the transfer area holds files only.` : ""}`);
    });
  }

  function move(from, to, items) {
    return run("move", async () => {
      for (const item of items) await from.place.move(item, to.folder);
      toast(`Moved ${items.length} item${items.length === 1 ? "" : "s"} to ${to.where()}.`);
    });
  }

  /** Files dropped from the desktop, or chosen with Upload. */
  function upload(pane, files) {
    const list = [...files];
    if (!list.length) return;
    return run("upload", async (signal) => {
      let n = 0;
      for (const f of list) {
        n++;
        await pane.place.upload(pane.folder, f.name, f, (fr) => progress(`Uploading ${f.name} (${n} of ${list.length})`, fr), signal);
      }
      toast(`Uploaded ${n} file${n === 1 ? "" : "s"} to ${pane.where()}.`);
    });
  }

  /** One column. A `fixed` one stays on the place it starts with, under a heading. */
  function filePane(start, fixed, folder) {
    const pane = { place: null, folder: null, parents: [], entries: [], selected: new Set() };
    const switcher = fixed ? h("h2", {}, icon("inbox"), "Transfer area")
      : h("div", { class: "segmented", role: "group", "aria-label": "Place" });
    const crumbs = h("div", { class: "crumbs", role: "navigation", "aria-label": "Folder" });
    const tools = h("div", { class: "row file-tools" });
    const selbar = h("div", { class: "file-selbar", hidden: true });
    const body = h("div", { class: "file-body" });
    const foot = h("div", { class: "meta file-foot" });
    const fileInput = h("input", { type: "file", multiple: true, hidden: true, onchange: () => { upload(pane, fileInput.files); fileInput.value = ""; } });
    pane.el = h("div", { class: fixed ? "file-pane file-pane--transfer" : "file-pane", role: "group", "aria-label": fixed ? "Transfer area" : start === "host" ? "Right column" : "Left column" }, h("div", { class: "file-head" }, switcher, tools), crumbs, selbar, body, foot, fileInput);

    const places = () => [["vault", "Sidecar", "hard-drive"], ...(sync.on ? [["synced", "Synced", "folder-sync"]] : []),
      ...addonFolders().map(([a, name]) => [`addon:${a.id}:${name}`, name, a.icon]), ["usb", "USB drives", "usb"], ["host", "This computer", "laptop"]];
    const addonFolders = () => addons.list.filter(isInstalled).flatMap((a) => a.folders.map((name) => [a, name]));
    const hostState = { place: null };

    function where() {
      const p = pane.place;
      const trail = pane.trail || [];
      const tail = trail.length ? trail[trail.length - 1].name : (p.rootName || "");
      return tail ? `${p.label} › ${tail}` : p.label;
    }
    pane.where = where;

    async function setPlace(id, at) {
      if (id === "synced") pane.place = syncedPlace();
      else if (id === "vault") pane.place = vaultPlace();
      else if (id === "transfer") pane.place = transferPlace();
      else if (id === "usb") pane.place = usbPlace();
      else if (id.startsWith("addon:")) {
        const found = addonFolders().find(([a, name]) => id === `addon:${a.id}:${name}`);
        if (!found) return setPlace("vault");
        pane.place = addonPlace(...found);
      } else pane.place = hostState.place || hostNothingPlace();
      pane.folder = at || pane.place.root;
      pane.trail = [];
      pane.parents = pane.place.id === "host" && pane.place.root ? [pane.place.root] : [];
      drawSwitcher();
      await refresh();
    }

    function drawSwitcher() {
      if (fixed) return;
      switcher.replaceChildren(...places().map(([pid, label, ic]) => h("button", {
        type: "button", "aria-pressed": String(!!pane.place && pid === pane.place.id), "aria-label": label, title: label, onclick: () => setPlace(pid),
      }, icon(ic), h("span", { class: "place-label" }, pid === "usb" ? "USB" : label))));
    }

    function setHost(place) {
      hostState.place = place;
      setPlace("host");
    }

    async function openHostFolder(handle) {
      try {
        if (!handle) {
          handle = await window.showDirectoryPicker({ id: "sidecar-files", mode: "readwrite" });
        } else if ((await handle.requestPermission({ mode: "readwrite" })) !== "granted") {
          return;
        }
        hostMemory.set(handle);
        setHost(hostPlace(handle));
      } catch (e) {
        if (e && e.name === "AbortError") return; // closed the picker
        toast(e.message || String(e));
      }
    }

    async function hostEmpty() {
      const pickFolder = h("input", { type: "file", webkitdirectory: true, hidden: true, onchange: () => pickFolder.files.length && setHost(pickedPlace(pickFolder.files)) });
      const pickFiles = h("input", { type: "file", multiple: true, hidden: true, onchange: () => pickFiles.files.length && setHost(pickedPlace(pickFiles.files)) });
      const remembered = hasFolderAccess ? await hostMemory.get() : null;
      const actions = hasFolderAccess
        ? [h("button", { type: "button", onclick: () => openHostFolder(null) }, icon("folder-open"), "Open a folder"),
          remembered ? h("button", { type: "button", class: "ghost", onclick: () => openHostFolder(remembered) }, icon("history"), `Reopen “${remembered.name}”`) : null]
        : [h("button", { type: "button", onclick: () => pickFolder.click() }, icon("folder-open"), "Choose a folder"),
          h("button", { type: "button", class: "ghost", onclick: () => pickFiles.click() }, icon("file"), "Choose files")];
      body.replaceChildren(h("div", { class: "file-empty" },
        icon("laptop", "sc-icon--lg"),
        h("p", {}, hasFolderAccess
          ? "Open a folder on this computer to browse it here. Your browser asks first, and Sidecar sees only that folder."
          : "This browser can't open folders for Sidecar, but you can pick files or a folder to copy in. Files copied here are downloaded."),
        h("div", { class: "row" }, actions), pickFolder, pickFiles));
      foot.textContent = hasFolderAccess ? "" : "Copies to this side go to your Downloads folder.";
    }

    async function refresh() {
      const p = pane.place;
      if (!p) return;
      pane.selected.clear();
      renderTools();
      if (p.needsVault) {
        await vault.refresh().catch(() => {});
        if (vault.state !== "unlocked") {
          crumbs.replaceChildren(); foot.textContent = ""; renderSel();
          body.replaceChildren(vaultGate(() => refresh()));
          return;
        }
        if (pane.place !== p) return;
        renderTools();
      }
      if (p.empty) { crumbs.replaceChildren(); renderSel(); return hostEmpty(); }
      if (!body.firstChild || body.querySelector(".gate, .file-empty")) body.replaceChildren(skeleton(4));
      try {
        const r = await p.list(pane.folder, pane.parents);
        if (pane.place !== p) return; // switched while loading
        pane.entries = r.entries;
        pane.trail = r.path;
        foot.textContent = r.footer || "";
        renderTools();
        renderCrumbs(r.path);
        renderList();
        for (const o of panes) if (o !== pane && o.place) o.renderSel();
      } catch (e) {
        if (pane.place !== p) return;
        if (e.status === 404 && pane.folder !== p.root) { pane.folder = p.root; pane.parents = p.root ? [p.root] : []; return refresh(); }
        body.replaceChildren(errorBox(e));
      }
    }
    pane.refresh = () => refresh();
    pane.renderSel = () => renderSel();
    /** Lists again after a change made elsewhere, keeping the selection. Leaves an unchanged list alone. */
    pane.reload = async () => {
      const p = pane.place, folder = pane.folder;
      const r = await p.list(folder, pane.parents).catch(() => null); // the next change may work
      if (!r || pane.place !== p || pane.folder !== folder || body.querySelector(".skeleton")) return;
      const key = (list) => JSON.stringify(list.map((e) => [e.key, e.size, e.modified]));
      foot.textContent = r.footer || "";
      if (key(r.entries) === key(pane.entries)) return;
      pane.entries = r.entries;
      const still = new Set(r.entries.map((e) => e.key));
      for (const k of pane.selected) if (!still.has(k)) pane.selected.delete(k);
      renderList();
    };

    function go(ref, parents) {
      pane.folder = ref;
      pane.parents = parents;
      refresh();
    }

    function renderCrumbs(path) {
      const p = pane.place;
      if (fixed) {
        crumbs.replaceChildren(h("span", { class: "tag" }, icon("lock-open"), "Not encrypted"));
        return;
      }
      const items = [];
      const rootLabel = p.id === "host" ? (p.rootName || p.label) : p.label;
      // Host paths are handles from the root down; Sidecar paths are folder entries.
      const trail = p.id === "host" ? path.slice(1) : path;
      items.push(trail.length
        ? h("button", { type: "button", class: "link", onclick: () => go(p.root, p.root ? [p.root] : []) }, rootLabel)
        : h("span", { "aria-current": "page" }, rootLabel));
      trail.forEach((c, i) => {
        items.push(icon("chevron-right", "crumb-sep"));
        const last = i === trail.length - 1;
        const parents = p.id === "host" ? path.slice(0, i + 2).map((x) => x.ref) : [];
        items.push(last ? h("span", { "aria-current": "page" }, c.name)
          : h("button", { type: "button", class: "link", onclick: () => go(c.ref, parents) }, c.name));
      });
      if (p.id === "usb" && pane.folder) items.push(ejectButton(pane.folder.split("/")[0]));
      crumbs.replaceChildren(...items);
    }

    function up() {
      const p = pane.place;
      if (p.id === "host" || p.picked) {
        if (pane.parents.length <= 1) return;
        const parents = pane.parents.slice(0, -1);
        go(parents[parents.length - 1], parents);
      } else if (p.up) {
        if (pane.folder) go(p.up(pane.folder), []);
      } else if (pane.folder) {
        api("GET", `/api/files?folder=${encodeURIComponent(pane.folder)}`).then((r) => {
          go(r.folder.parent || null, []);
        }).catch((e) => toast(e.message));
      }
    }

    function renderTools() {
      const p = pane.place;
      const atRoot = p.id === "host" || p.picked ? pane.parents.length <= 1 : !pane.folder;
      tools.replaceChildren(...[
        p.flat || p.empty || (p.needsVault && vault.state !== "unlocked") ? null : iconButton("corner-left-up", "Up one folder", up, atRoot),
        p.canMkdir && !p.empty && (!p.needsVault || vault.state === "unlocked") ? iconButton("folder-plus", "New folder", newFolder) : null,
        p.canUpload && (!p.needsVault || vault.state === "unlocked") ? iconButton("upload", "Upload files from this computer", () => fileInput.click()) : null,
        p.id === "host" && !p.empty ? iconButton("x", hasFolderAccess ? "Close this folder" : "Clear picked files", () => { hostState.place = null; setPlace("host"); }) : null,
        p.empty ? null : iconButton("refresh-cw", "Refresh", () => refresh())].filter(Boolean));
    }

    function iconButton(ic, label, onclick, disabled) {
      return h("button", { type: "button", class: "ghost small icon-only", title: label, "aria-label": label, onclick, disabled: !!disabled }, icon(ic));
    }

    function renderList() {
      const p = pane.place;
      if (p.id === "usb" && !pane.folder) return renderDrives();
      if (!pane.entries.length) {
        body.replaceChildren(h("div", { class: "file-empty" },
          icon(p.id === "transfer" ? "inbox" : "folder-open", "sc-icon--lg"),
          h("p", {}, p.id === "transfer" ? "Nothing waiting. Drop files here, or select some on either side and copy them in."
            : p.picked ? "Nothing here."
            : p.id === "synced" && !pane.folder ? "Nothing syncs yet. Add a connection on the Sync page."
            : p.canUpload ? "This folder is empty. Drop files here, or copy them from another column." : "This folder is empty.")));
        renderSel();
        return;
      }
      const all = h("input", { type: "checkbox", "aria-label": "Select all", onchange: () => {
        pane.selected.clear();
        if (all.checked) for (const e of pane.entries) pane.selected.add(e.key);
        renderList();
      } });
      all.checked = pane.selected.size === pane.entries.length;
      all.indeterminate = pane.selected.size > 0 && !all.checked;
      const rows = pane.entries.map((e) => row(e));
      body.replaceChildren(h("div", { class: "file-list-head meta" }, all, h("span", {}, "Name"), h("span", { class: "file-size" }, "Size"), h("span", { class: "file-date" }, "Modified"), h("span", {})),
        h("ul", { class: "file-list", "aria-label": `Files in ${where()}` }, rows));
      renderSel();
    }

    function renderDrives() {
      body.replaceChildren(pane.entries.length
        ? h("ul", { class: "file-list file-drives", "aria-label": "USB drives" }, pane.entries.map((e) => h("li", {},
          h("button", { type: "button", class: "file-name", title: e.name, disabled: e.state === "encrypted" || e.state === "unsupported", onclick: () => openDrive(e) },
            icon("usb"), h("span", { class: "name" }, e.name)),
          h("span", { class: "meta" }, e.note),
          h("span", { class: "meta file-size" }, fmtSize(e.size)),
          e.state === "open" ? ejectButton(e.ref) : h("span"))))
        : h("div", { class: "file-empty" }, icon("usb", "sc-icon--lg"),
          h("p", {}, "No USB drive found. Plug one into Sidecar's own USB ports and it shows up here.")));
      renderSel();
    }

    function ejectButton(id) {
      const p = pane.place;
      const b = h("button", { type: "button", class: "ghost small", title: `Eject ${p.nameOf(id)}`, onclick: async () => {
        if (job) { toast("Wait for the copy in progress to finish."); return; }
        b.disabled = true;
        b.textContent = "Ejecting…";
        try {
          await p.eject(id);
          toast(`You can unplug ${p.nameOf(id)} now.`);
          if (pane.place === p && pane.folder) go(null, []); else refresh();
          panes.forEach((o) => { if (o !== pane && o.place && o.place.id === "usb") o.refresh(); });
        } catch (err) { toast(err.message); refresh(); }
      } }, "Eject");
      return b;
    }

    async function openDrive(e) {
      const p = pane.place;
      body.replaceChildren(skeleton(4));
      try {
        await p.open(e.ref);
        if (pane.place === p) go(e.ref, []);
      } catch (err) {
        toast(err.message);
        if (pane.place === p) refresh();
      }
    }

    // Drives come and go while the page is open. Only redraws when something changed.
    let looking = false;
    async function lookForDrives() {
      const p = pane.place;
      if (looking || job || document.hidden || !p || p.id !== "usb" || vault.state !== "unlocked" || body.querySelector(".skeleton")) return;
      const folder = pane.folder;
      looking = true;
      try {
        const now = await p.drives();
        if (pane.place !== p || pane.folder !== folder || body.querySelector(".skeleton")) return;
        if (!folder) {
          const key = (list) => JSON.stringify(list.map((e) => [e.ref, e.name, e.state, e.size]));
          if (key(now) !== key(pane.entries)) { pane.entries = now; renderList(); }
        } else if (!now.some((e) => e.ref === folder.split("/")[0])) {
          toast("The USB drive was unplugged.");
          go(null, []);
        }
      } catch { /* the next look may work */ } finally { looking = false; }
    }
    const driveTimer = setInterval(lookForDrives, 4000);

    function row(e) {
      const p = pane.place;
      const check = h("input", { type: "checkbox", "aria-label": `Select ${e.name}`, onchange: () => {
        if (check.checked) pane.selected.add(e.key); else pane.selected.delete(e.key);
        renderList();
      } });
      check.checked = pane.selected.has(e.key);
      const name = h("button", { type: "button", class: "file-name", title: e.name, onclick: () => openEntry(e) },
        icon(fileIcon(e)), h("span", { class: "name" }, e.name));
      const actions = h("div", { class: "file-actions" },
        e.kind === "file" && p.url ? iconButton("download", `Download ${e.name}`, () => downloadUrl(p.url(e, false))) : null,
        p.canRename ? iconButton("pencil", `Rename ${e.name}`, () => rename(li, e)) : null,
        p.remove ? deleteButton(e) : null);
      const li = h("li", { class: pane.selected.has(e.key) ? "selected" : undefined },
        check, name,
        h("span", { class: "meta file-size" }, e.kind === "folder" ? "" : fmtSize(e.size)),
        h("span", { class: "meta file-date" }, fmtDate(e.modified)),
        actions);
      return li;
    }

    function openEntry(e) {
      const p = pane.place;
      if (e.kind === "folder") {
        if (p.id === "host" || p.picked) go(e.ref, [...pane.parents, e.ref]);
        else go(e.ref, []);
        return;
      }
      if (viewKind(e.name)) {
        const files = pane.entries.filter((x) => x.kind === "file" && viewKind(x.name));
        closeViewer = openViewer(files, files.indexOf(e), p, fileIcon);
        viewerNeedsVault = !!p.needsVault;
        return;
      }
      if (!viewable(e.name)) {
        if (p.url) downloadUrl(p.url(e, false));
        else toast(`Sidecar can't show “${e.name}”. Open it from this computer's own file explorer.`);
        return;
      }
      if (p.url) window.open(p.url(e, true), "_blank", "noopener");
      else p.view(e).catch((err) => toast(err.message));
    }

    function deleteButton(e) {
      const b = iconButton("trash-2", `Delete ${e.name}`, async () => {
        // Two clicks: the first arms the button, as in Notes. No browser dialog.
        if (b.dataset.armed !== "1") {
          b.dataset.armed = "1";
          b.classList.add("armed");
          b.replaceChildren(icon("trash-2"), e.kind === "folder" ? "Delete folder?" : "Delete?");
          setTimeout(() => { if (b.isConnected) { b.dataset.armed = ""; b.classList.remove("armed"); b.replaceChildren(icon("trash-2")); } }, 4000);
          return;
        }
        try {
          await pane.place.remove(e);
          toast(`Deleted “${e.name}”.`);
        } catch (err) { toast(err.message); }
        refresh();
        refreshOthers(pane);
      });
      return b;
    }

    function inlineName(initial, onSave, onCancel) {
      const input = h("input", { type: "text", value: initial, "aria-label": "Name", maxlength: "200" });
      let finished = false;
      const finish = async (save) => {
        if (finished) return;
        finished = true;
        if (save && input.value.trim() && input.value.trim() !== initial) {
          try { await onSave(input.value.trim()); }
          catch (err) { toast(err.message); finished = false; input.focus(); return; }
        } else onCancel();
      };
      input.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") { ev.preventDefault(); finish(true); }
        if (ev.key === "Escape") { ev.preventDefault(); finish(false); }
      });
      input.addEventListener("blur", () => finish(true));
      // Call once the input is in the page.
      input.start = () => { input.focus(); const dot = initial.lastIndexOf("."); input.setSelectionRange(0, dot > 0 ? dot : initial.length); };
      return input;
    }

    function rename(li, e) {
      const slot = li.querySelector(".file-name");
      const input = inlineName(e.name, async (name) => {
        await pane.place.rename(e, name);
        refresh();
      }, () => refresh());
      slot.replaceWith(h("div", { class: "file-name editing" }, icon(fileIcon(e)), input));
      input.start();
    }

    function newFolder() {
      const list = body.querySelector(".file-list") || (() => { const ul = h("ul", { class: "file-list" }); body.replaceChildren(ul); return ul; })();
      const input = inlineName("", async (name) => {
        await pane.place.mkdir(pane.folder, name, false);
        refresh();
      }, () => refresh());
      input.placeholder = "Folder name";
      list.prepend(h("li", { class: "selected" }, h("span"), h("div", { class: "file-name editing" }, icon("folder"), input), h("span"), h("span"), h("span")));
      input.start();
    }

    /** The button that sends the selection to the folder open in `to`, or why there's none. */
    function sendTo(to, items) {
      const p = pane.place, op = to.place;
      if (op.needsVault && vault.state !== "unlocked") return { hint: "Unlock Sidecar to copy there." };
      if (p.id === "vault" && op.id === "vault") {
        if (pane.folder === to.folder) return {};
        return { button: h("button", { type: "button", class: "small", onclick: () => move(pane, to, items) }, icon("folder-input"), h("span", { class: "name" }, `Move to ${to.where()}`)) };
      }
      if (op.id === "synced" && op.readOnly) return { hint: "Open a folder in Synced to copy to it." };
      if (op.readOnly) return { hint: op.id === "usb" && !to.folder ? "Open a drive to copy to it." : "The open drive is read-only." };
      if ((p.id === "host" && op.id === "host") || (p.addon && op.addon && p.id === op.id && pane.folder === to.folder)) return {};
      // The transfer area is flat, so a folder on its own has nowhere to go.
      if (op.flat && items.every((e) => e.kind === "folder")) return { hint: "The transfer area holds files, not folders." };
      const dest = op.id === "host" && !op.writable ? "Downloads" : to.where();
      return { button: h("button", { type: "button", class: fixed || op.flat ? "ghost small" : "small", title: `Copy to ${dest}`, onclick: () => copy(pane, to, items) },
        icon(op.icon), h("span", { class: "name" }, `Copy to ${dest}`)) };
    }

    function renderSel() {
      const n = pane.selected.size;
      selbar.hidden = n === 0;
      if (!n) { selbar.replaceChildren(); return; }
      const items = pane.entries.filter((e) => pane.selected.has(e.key));
      const p = pane.place;
      // Straight across first, then the transfer area.
      const others = [left, right, middle].filter((o) => o !== pane && o.place);
      const targets = [], hints = [];
      const seen = new Set();
      for (const o of others) {
        const { button, hint } = sendTo(o, items);
        // Both sides can show the same folder: offer it once.
        if (button && !seen.has(button.textContent)) { seen.add(button.textContent); targets.push(button); }
        if (hint && !hints.includes(hint)) hints.push(hint);
      }
      const del = p.remove ? h("button", { type: "button", class: "danger small", onclick: async () => {
        if (del.dataset.armed !== "1") {
          del.dataset.armed = "1";
          del.textContent = `Delete ${n} item${n === 1 ? "" : "s"}?`;
          setTimeout(() => { if (del.isConnected) { del.dataset.armed = ""; del.textContent = "Delete"; } }, 4000);
          return;
        }
        let failed = 0;
        for (const e of items) { try { await p.remove(e); } catch { failed++; } }
        toast(failed ? `${failed} item${failed === 1 ? "" : "s"} couldn't be deleted.` : `Deleted ${n} item${n === 1 ? "" : "s"}.`);
        refresh();
        refreshOthers(pane);
      } }, "Delete") : null;
      selbar.replaceChildren(...[h("span", { class: "meta" }, `${n} selected`), ...targets,
        ...hints.map((t) => h("span", { class: "meta file-hint" }, t)), del, h("button", { type: "button", class: "ghost small", onclick: () => { pane.selected.clear(); renderList(); } }, "Clear")].filter(Boolean));
    }

    // Files dragged in from the desktop upload into Sidecar places.
    pane.el.addEventListener("dragover", (ev) => {
      if (!pane.place || !pane.place.canUpload || !ev.dataTransfer || ![...ev.dataTransfer.types].includes("Files")) return;
      ev.preventDefault();
      pane.el.classList.add("drop");
    });
    pane.el.addEventListener("dragleave", (ev) => { if (!pane.el.contains(ev.relatedTarget)) pane.el.classList.remove("drop"); });
    pane.el.addEventListener("drop", (ev) => {
      pane.el.classList.remove("drop");
      if (!pane.place || !pane.place.canUpload) return;
      ev.preventDefault();
      const files = [...ev.dataTransfer.files].filter((f) => f.size > 0 || f.type);
      if (!files.length) { toast("Drop files, not folders. To copy a folder, open it on the left or right."); return; }
      upload(pane, files);
    });

    // Re-render when the vault locks or unlocks elsewhere.
    const onVault = () => { if (pane.place && pane.place.needsVault) refresh(); else renderSel(); };
    // An add-on was installed or removed.
    const onAddons = () => {
      if (pane.place && pane.place.addon && pane.place.id !== "synced" && !places().some(([pid]) => pid === pane.place.id)) setPlace("vault");
      else drawSwitcher();
    };
    addons.listeners.add(onAddons);
    // Sync was turned on or off, or a connection was added.
    let syncOn = sync.on;
    const unwatch = fixed ? () => {} : sync.watch(() => { if (sync.on !== syncOn) { syncOn = sync.on; drawSwitcher(); } });
    vault.listeners.add(onVault);
    pane.dispose = () => { vault.listeners.delete(onVault); addons.listeners.delete(onAddons); unwatch(); clearInterval(driveTimer); };

    // Opened by its address: the add-on list may still be on its way.
    if (start.startsWith("addon:") && addons.available === null) addons.refresh().then(() => setPlace(start));
    else setPlace(start, folder);
    return pane;
  }

  // Files also arrive from the This computer page and LocalSend: show them as they land.
  const events = new EventSource("/api/host/events");
  events.onmessage = (m) => {
    let ev;
    try { ev = JSON.parse(m.data); } catch { return; }
    if (ev.type === "files_changed" && !job) middle.reload();
  };

  return () => { if (job) job.abort(); events.close(); closeViewer(); vault.listeners.delete(onLock); panes.forEach((p) => p.dispose()); };
}
