// Sync's state, shared by the Sync page and the Synced folder on the Files page
// (docs/sync.md). The work itself is done on the Sidecar; this only asks how it's going.

import { api } from "./core.js";
import { vault } from "./vault.js";

export const KINDS = {
  ssh: { label: "Linux server", icon: "server", name: "Home server" },
  smb: { label: "Windows share or NAS", icon: "hard-drive", name: "NAS" },
  nextcloud: { label: "Nextcloud", icon: "cloudy", name: "Nextcloud" },
  onedrive: { label: "OneDrive", icon: "cloud", name: "OneDrive", cloud: true, signIn: true },
  dropbox: { label: "Dropbox", icon: "box", name: "Dropbox", cloud: true, signIn: true },
  drive: { label: "Google Drive", icon: "triangle", name: "Google Drive", cloud: true, signIn: true },
  s3: { label: "S3 storage", icon: "database", name: "S3 storage", cloud: true },
};

export const sync = {
  /** The last answer; null while unknown or while the vault is locked. */
  status: null,
  error: null,
  listeners: new Set(),
  timer: null,
  watchers: 0,
  get on() { return !!this.status && this.status.engine.state === "ready"; },
  async refresh() {
    clearTimeout(this.timer);
    try {
      if (vault.state && vault.state !== "unlocked") this.status = null;
      else [this.status, this.error] = [await api("GET", "/api/sync"), null];
    } catch (e) {
      if (e.status === 0) return this.again(); // the heartbeat deals with a missing Sidecar
      [this.status, this.error] = [null, e.status === 423 ? null : e];
    }
    for (const fn of this.listeners) fn();
    this.again();
  },
  /** Looks again soon while something is going on, and now and then otherwise. */
  again() {
    clearTimeout(this.timer);
    if (!this.watchers) return;
    const s = this.status;
    const busy = s && (s.engine.state === "downloading" || s.connections.some((c) => c.state === "syncing"));
    this.timer = setTimeout(() => (document.hidden ? this.again() : this.refresh()), busy ? 1500 : 10000);
  },
  /** Asks for something (a SyncRequest) and shows what changed. */
  async ask(what, fields = {}) {
    const answer = await api("POST", "/api/sync", { do: what, ...fields });
    await this.refresh();
    return answer;
  },
  /** Keeps the state fresh until the returned function is called. */
  watch(fn) {
    this.listeners.add(fn);
    this.watchers++;
    this.refresh();
    return () => {
      if (this.listeners.delete(fn)) this.watchers--;
      if (!this.watchers) clearTimeout(this.timer);
    };
  },
};

// The Synced folder opens a moment after the vault does.
vault.listeners.add(() => {
  if (!sync.watchers) return;
  sync.refresh();
  setTimeout(() => sync.watchers && sync.refresh(), 1500);
});
