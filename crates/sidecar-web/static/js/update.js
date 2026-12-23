// Software updates: the Settings card and the notice on Home.

import { api, errorBox, h, icon, skeleton, timeAgo, toast } from "./core.js";
import { fact } from "./ui.js";
import { power } from "./power.js";
import { vault } from "./vault.js";

const BUSY = {
  checking: "Looking for a newer version…",
  downloading: "Downloading",
  installing: "Installing. The Sidecar restarts by itself in a moment.",
  restarting: "Restarting…",
  trial: "Making sure the new version works. This takes about a minute.",
};

const megabytes = (bytes) => `${Math.max(1, Math.round(bytes / 1e6))} MB`;
const seconds = (unix) => timeAgo(unix * 1000);

/**
 * Follows a running check or update until it's done, or until the restart takes this page
 * away. `power.expecting` makes the disconnected screen say that's expected.
 */
const watcher = {
  timer: null,
  listeners: new Set(),
  async poll() {
    clearTimeout(this.timer);
    let s;
    try { s = await api("GET", "/api/update"); } catch (e) {
      if (e.status !== 0 && !power.expecting) throw e;
      this.timer = setTimeout(() => this.poll().catch(() => {}), 1500);
      return null;
    }
    const updating = ["downloading", "installing", "restarting"].includes(s.phase);
    if (updating) power.expecting = "update";
    else if (power.expecting === "update") power.expecting = null;
    for (const fn of this.listeners) fn(s);
    if (s.phase !== "idle") this.timer = setTimeout(() => this.poll().catch(() => {}), 1000);
    return s;
  },
};

export function updateCard() {
  const body = h("div", {}, skeleton(2));
  const slot = h("div", {});
  let waiting = false; // a check was started and hasn't shown up in the status yet

  const start = async (path) => {
    waiting = true;
    try {
      await api("POST", path);
      // The unit takes a moment to start; until then the status still says "idle".
      setTimeout(() => { waiting = false; watcher.poll().catch(fail); }, 1000);
    } catch (e) { waiting = false; throw e; }
  };
  const fail = (e) => body.replaceChildren(errorBox(e));

  function checkButton() {
    const b = h("button", { type: "button", class: "ghost", onclick: async () => {
      b.disabled = true; b.setAttribute("aria-busy", "true");
      try { await start("/api/update/check"); } catch (e) {
        toast(e.message); b.disabled = false; b.removeAttribute("aria-busy");
      }
    } }, icon("refresh-cw"), "Check for updates");
    return b;
  }

  function installButton(offer) {
    return h("button", { type: "button", onclick: () => {
      const go = h("button", { type: "button", onclick: async () => {
        go.disabled = true; cancel.disabled = true;
        go.setAttribute("aria-busy", "true");
        try {
          await start("/api/update/install");
          power.expecting = "update";
          vault.set("locked");
          slot.replaceChildren();
        } catch (e) { slot.replaceChildren(errorBox(e)); }
      } }, icon("download"), "Install and restart");
      const cancel = h("button", { type: "button", class: "ghost", onclick: () => slot.replaceChildren() }, "Cancel");
      slot.replaceChildren(h("div", { class: "confirm", role: "group", "aria-label": `Install ${offer.version}?` },
        h("strong", {}, `Install ${offer.version}?`),
        h("p", { class: "muted" }, `Your vault locks now, and the Sidecar restarts once the download (${megabytes(offer.size)}) is done. It takes a few minutes. Your account, notes and files stay. If the new version doesn't work, the Sidecar goes back to this one by itself.`),
        h("div", { class: "row" }, go, cancel)));
      cancel.focus();
    } }, icon("download"), `Install ${offer.version}`);
  }

  function busy(s) {
    const percent = s.phase === "downloading" && s.progress !== null ? s.progress : null;
    const bar = h("span");
    if (percent !== null) bar.style.width = `${percent}%`;
    return h("div", { class: "update-state", role: "status" },
      h("p", {}, BUSY[s.phase], percent === null ? "" : ` (${percent}%)`),
      percent === null ? null : h("div", { class: "sc-progress", "aria-hidden": "true" }, bar));
  }

  function outcome(last) {
    if (!last) return null;
    if (last.ok) {
      return fact("history", "Last update", `${last.from} to ${last.to}, ${seconds(last.at)}`);
    }
    return null;
  }

  function autoSwitch(on) {
    const box = h("input", { type: "checkbox", role: "switch", class: "sc-switch", id: "update-auto", checked: on ? true : null });
    box.addEventListener("change", async () => {
      box.disabled = true;
      try { draw(await api("PUT", "/api/update/auto-check", { on: box.checked })); } catch (e) {
        box.checked = !box.checked; box.disabled = false; toast(e.message);
      }
    });
    return h("div", { class: "toggle" }, h("label", { class: "inline", for: "update-auto" }, box,
      h("span", {}, icon("calendar-clock"), "Check once a day", h("span", { class: "hint" },
        "Asks GitHub whether there's a newer version. Nothing is installed until you say so."))));
  }

  function draw(s) {
    if (waiting) return;
    if (!s.supported) {
      body.replaceChildren(
        h("dl", { class: "facts" }, fact("tag", "Installed", s.current || "Built from source")),
        h("p", { class: "muted" }, "This Sidecar was installed from source. To update it, run deploy/install.sh again on a newer checkout."));
      return;
    }
    const idle = s.phase === "idle";
    const failed = idle && s.last && !s.last.ok ? s.last : null;
    if (!idle) slot.replaceChildren();
    body.replaceChildren(...[
      failed ? h("div", { class: "sc-callout sc-callout--warn", role: "status" }, icon("triangle-alert"),
        h("span", {}, `${failed.to} didn't work, so the Sidecar went back to ${failed.from}: ${failed.reason}. Nothing of yours was changed.`)) : null,
      h("dl", { class: "facts" },
        fact("tag", "Installed", s.current || "Unknown"),
        fact("package", "Newest", s.available ? [icon("download"), s.available.version] : s.checked_at ? "You have it" : "Not checked yet",
          s.available ? "sc-info" : s.checked_at ? "ok" : ""),
        s.checked_at ? fact("clock", "Checked", seconds(s.checked_at)) : null,
        outcome(s.last)),
      idle && s.error ? h("div", { class: "update-state" }, h("p", { class: "error", role: "alert" }, `${s.error.charAt(0).toUpperCase()}${s.error.slice(1)}.`)) : null,
      idle
        ? h("div", { class: "row power-row" },
          s.available ? installButton(s.available) : null,
          checkButton(),
          s.available ? h("a", { class: "button ghost", href: s.available.url, target: "_blank", rel: "noopener" },
            icon("external-link"), "What's new") : null)
        : busy(s),
      slot,
      h("div", { class: "update-auto" }, autoSwitch(s.auto_check)),
    ].filter(Boolean));
  }

  watcher.listeners.add(draw);
  watcher.poll().catch(fail);
  const card = h("section", { class: "card", "aria-labelledby": "up-title" },
    h("div", { class: "card-head" }, h("h2", { id: "up-title" }, icon("download"), "Software update")), body);
  card.dispose = () => watcher.listeners.delete(draw);
  return card;
}

/** Home: a newer version is out, or the last update went back. Hidden otherwise. */
export function updateNotice() {
  const el = h("div", { class: "sc-callout sc-callout--info", role: "status", hidden: true });
  api("GET", "/api/update").then((s) => {
    if (!s.supported || s.phase !== "idle" || !s.available) return;
    el.replaceChildren(icon("download"), h("span", {}, `Sidecar ${s.available.version} is available. `,
      h("a", { href: "#/settings" }, "Update it in Settings")));
    el.hidden = false;
  }).catch(() => {});
  return el;
}
