// Applies the saved theme before the page paints, so there's no flash of the default.
// Loaded in <head> without defer. js/prefs.js later syncs with the copy saved on the Sidecar.
"use strict";
(function () {
  try {
    const p = JSON.parse(localStorage.getItem("sidecar.theme") || "null");
    if (!p) return;
    const root = document.documentElement;
    if (p.palette && p.palette !== "sidecar") root.dataset.palette = p.palette;
    if (p.mode === "light" || p.mode === "dark") root.dataset.theme = p.mode;
    if (p.density === "dense" || p.density === "comfy") root.dataset.density = p.density;
    if (p.sidebar === "collapsed") root.dataset.sidebar = p.sidebar;
  } catch { /* storage blocked: use the default theme */ }
})();
