// Sidecar service worker. It exists so the installed app opens even when the Sidecar is
// unplugged, and shows a clear message instead of a browser error page.
//
// It caches only the static app shell. It never caches API answers, so notes and other
// data are never stored on the host computer.
"use strict";

const CACHE = "sidecar-shell-v9";
const SHELL = [
  "/", "/assets/app.css", "/assets/icon.svg", "/assets/icon-small.svg", "/assets/icon-192.png",
  // The dashboard's ES modules (keep in step with JS_MODULES in src/api.rs; a test checks).
  "/assets/js/main.js",
  "/assets/js/core.js",
  "/assets/js/vault.js",
  "/assets/js/router.js",
  "/assets/js/prefs.js",
  "/assets/js/sidebar.js",
  "/assets/js/ui.js",
  "/assets/js/power.js",
  "/assets/js/update.js",
  "/assets/js/rescue.js",
  "/assets/js/heartbeat.js",
  "/assets/js/statusbar.js",
  "/assets/js/addons.js",
  "/assets/js/sync.js",
  "/assets/js/viewer.js",
  "/assets/js/home/clock.js",
  "/assets/js/home/calendar.js",
  "/assets/js/home/usage.js",
  "/assets/js/pages/home.js",
  "/assets/js/pages/addons.js",
  "/assets/js/pages/notes.js",
  "/assets/js/pages/files.js",
  "/assets/js/pages/sync.js",
  "/assets/js/pages/network.js",
  "/assets/js/pages/settings.js",
  "/assets/js/pages/remote.js",
  "/assets/js/remote/session.js",
  "/assets/js/remote/terminal.js",
  "/assets/js/remote/desktop.js",
];

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches.open(CACHE).then((c) => c.addAll(SHELL.map((u) => new Request(u, { credentials: "same-origin" }))))
      .then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches.keys().then((keys) => Promise.all(keys.filter((k) => k !== CACHE).map((k) => caches.delete(k))))
      .then(() => self.clients.claim()),
  );
});

self.addEventListener("fetch", (event) => {
  const url = new URL(event.request.url);
  if (event.request.method !== "GET" || url.origin !== self.location.origin) return;
  if (!SHELL.includes(url.pathname)) return; // API and everything else: straight to the network

  // Network first, so updates and sign-in redirects work; the cache is only a fallback.
  event.respondWith(
    fetch(event.request).then((res) => {
      if (res.ok && res.type === "basic") {
        const copy = res.clone();
        caches.open(CACHE).then((c) => c.put(event.request, copy));
      }
      return res;
    }).catch(() => caches.match(event.request).then((hit) => hit || Response.error())),
  );
});
