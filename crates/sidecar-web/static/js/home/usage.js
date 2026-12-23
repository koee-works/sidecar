// Home's usage card: how busy the Sidecar's processor, memory and storage are, and how warm it is.

import { api, fmtSize, h, icon } from "../core.js";
import { fact } from "../ui.js";

const HOT_C = 80; // a Pi 4 starts slowing itself down here
const MAX_C = 85; // and is at its slowest here

function uptimeText(secs) {
  const d = Math.floor(secs / 86400), hrs = Math.floor(secs / 3600) % 24, min = Math.floor(secs / 60) % 60;
  if (d) return `${d} d ${hrs} h`;
  return hrs ? `${hrs} h ${min} min` : `${min} min`;
}

/** One labelled bar. `set(share, text, warning)`: share is 0 to 1, or null when unknown. */
function meter(iconName, label) {
  const value = h("span", { class: "usage-value" }, "…");
  const fill = h("span");
  const bar = h("div", { class: "sc-progress", role: "meter", "aria-label": label, "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": "0" }, fill);
  fill.style.width = "0";
  return {
    el: h("div", { class: "usage-row" }, h("span", { class: "usage-label" }, icon(iconName), label), value, bar),
    set(share, text, warning) {
      const percent = Math.round(Math.min(1, Math.max(0, share || 0)) * 100);
      value.replaceChildren(...(warning ? [icon("triangle-alert"), `${text} · ${warning}`] : [text]));
      value.classList.toggle("warn", Boolean(warning));
      bar.classList.toggle("sc-progress--warn", Boolean(warning));
      fill.style.width = `${percent}%`;
      bar.setAttribute("aria-valuenow", String(percent));
      bar.setAttribute("aria-valuetext", value.textContent);
    },
  };
}

/** The card, and `refresh()` to call every few seconds. */
export function usageCard() {
  const cpu = meter("cpu", "Processor");
  const memory = meter("memory-stick", "Memory");
  const storage = meter("hard-drive", "Storage");
  const heat = meter("thermometer", "Temperature");
  const facts = h("dl", { class: "facts" });
  let last = null; // previous processor counters

  const amount = (m, a, warning) => {
    if (!a || !a.total) return m.set(null, "Unknown");
    const share = a.used / a.total;
    m.set(share, `${fmtSize(a.used)} of ${fmtSize(a.total)}`, share >= 0.9 ? warning : "");
  };

  return {
    el: h("section", { class: "card", "aria-labelledby": "usage-title" },
      h("div", { class: "card-head" }, h("h2", { id: "usage-title" }, icon("gauge"), "Sidecar usage")),
      h("div", { class: "usage" }, cpu.el, memory.el, storage.el, heat.el),
      facts),
    async refresh() {
      let u;
      try { u = await api("GET", "/api/usage"); } catch { return; } // keep the last reading
      if (!u.cpu) cpu.set(null, "Unknown");
      else if (last && u.cpu.total > last.total) {
        const share = (u.cpu.busy - last.busy) / (u.cpu.total - last.total);
        cpu.set(share, `${Math.round(Math.max(0, share) * 100)}%`);
      }
      last = u.cpu;
      amount(memory, u.memory, "nearly full");
      amount(storage, u.storage, "nearly full");
      heat.el.hidden = u.temperature_c === null; // not every computer has the sensor
      if (u.temperature_c !== null) heat.set(u.temperature_c / MAX_C, `${Math.round(u.temperature_c)} °C`, u.temperature_c >= HOT_C ? "hot, running slower" : "");
      facts.replaceChildren(...(u.uptime_secs === null ? [] : fact("power", "On for", uptimeText(u.uptime_secs))));
    },
  };
}
