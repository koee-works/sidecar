// Hash router: #/notes and so on. Each page renderer may return a cleanup function.

import { $ } from "./core.js";
import { renderHome } from "./pages/home.js";
import { renderNotes } from "./pages/notes.js";
import { renderNetwork } from "./pages/network.js";
import { renderSettings } from "./pages/settings.js";
import { renderFiles } from "./pages/files.js";
import { renderRemote } from "./pages/remote.js";

const routes = { home: renderHome, notes: renderNotes, files: renderFiles, remote: renderRemote, network: renderNetwork, settings: renderSettings };
let cleanup = null;

function currentRoute() {
  const m = location.hash.match(/^#\/([a-z]*)/);
  const name = (m && m[1]) || "home";
  return routes[name] ? name : "home";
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
  const name = currentRoute();
  for (const a of document.querySelectorAll("nav a")) {
    if (a.dataset.route === name) a.setAttribute("aria-current", "page"); else a.removeAttribute("aria-current");
  }
  const main = $("#main");
  main.replaceChildren();
  document.title = name === "home" ? "Sidecar" : `${name[0].toUpperCase()}${name.slice(1)} · Sidecar`;
  cleanup = routes[name](main) || null;
}
