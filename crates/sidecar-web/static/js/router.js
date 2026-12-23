// Hash router: #/notes, #/addon/music and so on. The part after the page name goes to the page. Each page renderer may return a cleanup function.

import { $ } from "./core.js";
import { renderHome } from "./pages/home.js";
import { renderNotes } from "./pages/notes.js";
import { renderNetwork } from "./pages/network.js";
import { renderSettings } from "./pages/settings.js";
import { renderFiles } from "./pages/files.js";
import { renderRemote } from "./pages/remote.js";
import { renderSync } from "./pages/sync.js";
import { renderAddon, renderAddons } from "./pages/addons.js";

const routes = { home: renderHome, notes: renderNotes, files: renderFiles, remote: renderRemote, sync: renderSync, network: renderNetwork, addons: renderAddons, addon: renderAddon, settings: renderSettings };
let cleanup = null;

function currentRoute() {
  const m = location.hash.match(/^#\/([a-z]*)(?:\/(.*))?$/);
  const name = (m && m[1]) || "home";
  return routes[name] ? [name, (m && m[2]) || ""] : ["home", ""];
}

/** Marks the open page in the sidebar. */
export function markNav() {
  const [name, rest] = currentRoute();
  const route = name === "addon" ? `addon/${rest}` : name;
  for (const a of document.querySelectorAll("nav a")) {
    if (a.dataset.route === route) a.setAttribute("aria-current", "page"); else a.removeAttribute("aria-current");
  }
}

/** Runs the open page's cleanup (saves an open note, stops timers) and forgets it. */
export async function leavePage() {
  if (cleanup) { try { await cleanup(); } catch { /* ignore */ } cleanup = null; }
}

/** Same as leavePage, without waiting: for when the Sidecar has stopped answering. */
export function dropPage() {
  if (cleanup) { try { cleanup(); } catch { /* the server is gone anyway */ } cleanup = null; }
}

export async function navigate() {
  await leavePage();
  const [name, rest] = currentRoute();
  markNav();
  const main = $("#main");
  main.replaceChildren();
  document.title = name === "home" ? "Sidecar" : `${name === "addons" ? "Add-ons" : `${name[0].toUpperCase()}${name.slice(1)}`} · Sidecar`;
  cleanup = routes[name](main, rest) || null;
}
