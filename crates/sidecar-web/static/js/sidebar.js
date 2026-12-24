// The left column: collapses to icons only, with each icon's name in a tooltip.

import { $, h, icon, toast } from "./core.js";
import { theme } from "./prefs.js";
import { vault } from "./vault.js";

const NARROW = matchMedia("(max-width: 48rem)"); // there the navigation is a bar of icons at the bottom

const collapsed = () => theme.prefs.sidebar === "collapsed";

function drawToggle() {
  const b = $("#sidebar-toggle");
  b.setAttribute("aria-label", collapsed() ? "Expand sidebar" : "Collapse sidebar");
  b.replaceChildren(icon(collapsed() ? "panel-left-open" : "panel-left-close", "sc-icon--md"));
}

/** Locks the vault while it is open, and unlocks or sets it up while it isn't. */
function drawVaultButton(state) {
  const b = $("#lock-btn");
  const [name, label] = { unlocked: ["lock", "Lock vault"], locked: ["lock-open", "Unlock vault"], uninitialized: ["vault", "Set up vault"] }[state];
  b.classList.toggle("sc-btn--gray", state === "unlocked");
  if (state === "unlocked") b.removeAttribute("aria-haspopup"); else b.setAttribute("aria-haspopup", "dialog");
  b.replaceChildren(icon(name), h("span", { class: "sidebar-label" }, label));
  b.hidden = false;
}

/**
 * Shows the name of an icon in the sidebar on hover and on keyboard focus, while the name
 * itself is hidden. One element on <body>, so the sidebar can scroll without clipping it.
 * Screen readers read the hidden name instead.
 */
function tooltips(sidebar) {
  const tip = h("div", { class: "sc-tooltip", "aria-hidden": "true", hidden: true });
  document.body.append(tip);
  let owner = null;
  const hide = () => { tip.hidden = true; owner = null; };
  function show(target) {
    const el = target.closest("a, button, .who");
    if (el === owner) return;
    hide();
    if (!el) return;
    const label = $(".sidebar-label", el);
    if (label && label.offsetWidth > 1) return; // the name is showing
    const text = label ? label.textContent : el.getAttribute("aria-label");
    if (!text) return;
    owner = el;
    tip.textContent = text;
    tip.hidden = false;
    const r = el.getBoundingClientRect();
    if (NARROW.matches) {
      tip.style.left = `${Math.max(0, Math.min(r.left, innerWidth - tip.offsetWidth))}px`;
      tip.style.top = `${r.top - tip.offsetHeight}px`;
    } else {
      tip.style.left = `${sidebar.getBoundingClientRect().right}px`;
      tip.style.top = `${r.top + (r.height - tip.offsetHeight) / 2}px`;
    }
  }
  sidebar.addEventListener("pointerover", (ev) => { if (ev.pointerType !== "touch") show(ev.target); });
  sidebar.addEventListener("pointerleave", hide);
  sidebar.addEventListener("focusin", (ev) => { if (ev.target.matches(":focus-visible")) show(ev.target); });
  sidebar.addEventListener("focusout", hide);
  sidebar.addEventListener("click", hide);
  sidebar.addEventListener("scroll", hide);
  document.addEventListener("keydown", (ev) => { if (ev.key === "Escape") hide(); });
}

export function startSidebar() {
  // theme.js already applied the cached choice; start from it until the saved one arrives.
  if (document.documentElement.dataset.sidebar === "collapsed") theme.prefs = { ...theme.prefs, sidebar: "collapsed" };
  drawToggle();
  theme.listeners.add(drawToggle);
  $("#sidebar-toggle").addEventListener("click", () => {
    theme.save({ ...theme.prefs, sidebar: collapsed() ? "expanded" : "collapsed" }).catch((e) => toast(e.message));
  });
  vault.listeners.add(drawVaultButton);
  if (vault.state) drawVaultButton(vault.state);
  tooltips($(".sidebar"));
}
