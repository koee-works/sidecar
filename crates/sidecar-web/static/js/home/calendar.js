// Home's calendar: one month at a time, with today marked. No events: a calendar that keeps
// them is for an add-on.

import { h, icon } from "../core.js";

const monthText = new Intl.DateTimeFormat(undefined, { month: "long", year: "numeric" });
const dayText = new Intl.DateTimeFormat(undefined, { dateStyle: "full" });
const weekdayShort = new Intl.DateTimeFormat(undefined, { weekday: "short" });
const weekdayLong = new Intl.DateTimeFormat(undefined, { weekday: "long" });

/** The day weeks start on where the browser is set to, 0 for Sunday. */
function firstWeekday() {
  const locale = new Intl.Locale(navigator.language);
  const info = locale.getWeekInfo ? locale.getWeekInfo() : locale.weekInfo;
  if (info) return info.firstDay % 7;
  // Not every browser knows this. Then: the large Sunday-first regions, else Monday.
  return ["US", "CA", "MX", "BR", "JP", "IN", "KR", "TW", "IL", "ZA"].includes(locale.maximize().region) ? 0 : 1;
}

/** The card, and `tick(now)` to call every second, which moves the mark at midnight. */
export function calendarCard() {
  const start = firstWeekday();
  let today = new Date();
  let shown = new Date(today.getFullYear(), today.getMonth(), 1);

  const isThisMonth = () => shown.getFullYear() === today.getFullYear() && shown.getMonth() === today.getMonth();
  const month = h("h2", { id: "calendar-title", "aria-live": "polite" });
  const go = (label, ic, by) => h("button", { type: "button", class: "sc-btn sc-btn--ghost sc-btn--gray sc-btn--1 sc-btn--icon", "aria-label": label, title: label,
    onclick: () => { shown = new Date(shown.getFullYear(), shown.getMonth() + by, 1); draw(); } }, icon(ic));
  const back = h("button", { type: "button", class: "sc-btn sc-btn--soft sc-btn--gray sc-btn--1",
    onclick: () => { shown = new Date(today.getFullYear(), today.getMonth(), 1); draw(); prev.focus(); } }, "Today");
  const prev = go("Previous month", "chevron-left", -1);
  const next = go("Next month", "chevron-right", 1);
  const days = h("tbody");

  function draw() {
    month.replaceChildren(icon("calendar-days"), monthText.format(shown));
    back.hidden = isThisMonth();
    // Always six weeks, so the card keeps its height from month to month.
    const lead = (shown.getDay() - start + 7) % 7;
    days.replaceChildren(...Array.from({ length: 6 }, (_, week) => h("tr", {}, Array.from({ length: 7 }, (_, day) => {
      const d = new Date(shown.getFullYear(), shown.getMonth(), 1 - lead + week * 7 + day);
      return h("td", {
        class: d.getMonth() === shown.getMonth() ? null : "is-outside",
        "aria-current": d.toDateString() === today.toDateString() ? "date" : null,
      }, h("time", { datetime: `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`, "aria-label": dayText.format(d) }, String(d.getDate())));
    }))));
  }

  // 2023-01-01 was a Sunday.
  const names = Array.from({ length: 7 }, (_, i) => new Date(2023, 0, 1 + start + i));
  draw();
  return {
    el: h("section", { class: "card", "aria-labelledby": "calendar-title" },
      h("div", { class: "card-head" }, month, h("div", { class: "calendar-nav" }, back, prev, next)),
      h("table", { class: "sc-calendar", "aria-labelledby": "calendar-title" },
        h("thead", {}, h("tr", {}, names.map((d) => h("th", { scope: "col", abbr: weekdayLong.format(d) }, weekdayShort.format(d))))),
        days)),
    tick(now) {
      if (now.toDateString() === today.toDateString()) return;
      const follow = isThisMonth();
      today = now;
      if (follow) shown = new Date(now.getFullYear(), now.getMonth(), 1);
      draw();
    },
  };
}
