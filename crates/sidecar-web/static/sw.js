// Sidecar service worker. It exists so the installed app opens even when the Sidecar is
// unplugged, and shows a clear message instead of a browser error page.
//
// It caches only the static app shell. It never caches API answers, so notes and other
// data are never stored on the host computer.
"use strict";

const CACHE = "sidecar-shell-v1";
const SHELL = ["/", "/assets/app.css", "/assets/app.js", "/assets/icon.svg", "/assets/icon-192.png"];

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
