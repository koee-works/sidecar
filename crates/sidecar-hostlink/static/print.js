"use strict";
// Print view: shows one transfer file and opens the host's print dialog, so the host's own
// printers and drivers do the work. Nothing is installed and Sidecar needs no printer setup.

document.addEventListener("DOMContentLoaded", async () => {
  const name = new URLSearchParams(location.search).get("file") || "";
  const url = `/api/host/files/${encodeURIComponent(name)}?inline=true`;
  const doc = document.getElementById("doc");
  const msg = document.getElementById("msg");
  document.getElementById("print").addEventListener("click", () => window.print());
  document.title = `${name} · Print · Sidecar`;

  const ext = (name.split(".").pop() || "").toLowerCase();
  try {
    if (ext === "pdf") {
      // The browser's PDF viewer has its own Print button and handles pages properly.
      location.replace(url);
      return;
    }
    if (["png", "jpg", "jpeg", "gif", "webp"].includes(ext)) {
      const img = document.createElement("img");
      img.alt = name;
      img.className = "print-img";
      await new Promise((ok, fail) => { img.onload = ok; img.onerror = fail; img.src = url; doc.append(img); });
    } else {
      const res = await fetch(url, { credentials: "same-origin" });
      if (!res.ok) throw new Error();
      const pre = document.createElement("pre");
      pre.className = "print-text";
      pre.textContent = await res.text();
      doc.append(pre);
    }
    window.print();
  } catch {
    msg.textContent = "Sidecar couldn't open that file for printing. It may have been deleted.";
    msg.className = "msg bad no-print";
  }
});
