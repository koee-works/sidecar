// Home's clock: the time and date where the host computer is.

import { h, icon } from "../core.js";
import { fact } from "../ui.js";

const timeText = new Intl.DateTimeFormat(undefined, { timeStyle: "short" });
const dateText = new Intl.DateTimeFormat(undefined, { weekday: "long", month: "long", day: "numeric", year: "numeric" });
const utcText = new Intl.DateTimeFormat(undefined, { timeStyle: "short", timeZone: "UTC" });

/** "New York (GMT-5)" */
function zoneText(now) {
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const offset = new Intl.DateTimeFormat("en", { timeZoneName: "shortOffset" }).formatToParts(now)
    .find((p) => p.type === "timeZoneName").value;
  return `${zone.split("/").pop().replaceAll("_", " ")} (${offset})`;
}

/** The card, and `tick(now)` to call every second. */
export function clockCard() {
  const time = h("time", { class: "sc-text-clock" });
  const date = h("p", { class: "muted" });
  const facts = h("dl", { class: "facts" });
  let shown = "";
  return {
    el: h("section", { class: "card clock", "aria-labelledby": "clock-title" },
      h("div", { class: "card-head" }, h("h2", { id: "clock-title" }, icon("clock"), "Clock")),
      h("div", { class: "clock-now" }, time, date),
      facts),
    tick(now) {
      const text = timeText.format(now);
      if (text === shown) return;
      shown = text;
      time.textContent = text;
      time.dateTime = now.toISOString();
      date.textContent = dateText.format(now);
      facts.replaceChildren(
        ...fact("map-pin", "Time zone", zoneText(now)),
        ...fact("globe", "UTC", utcText.format(now)));
    },
  };
}
