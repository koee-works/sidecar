// First-boot setup page. Creates the sign-in user, then sends you to the sign-in page.
"use strict";

const card = document.getElementById("card");

function h(tag, attrs = {}, ...children) {
  const n = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === "class") n.className = v;
    else if (k.startsWith("on")) n.addEventListener(k.slice(2), v);
    else n.setAttribute(k, v === true ? "" : v);
  }
  for (const c of children.flat()) if (c !== null && c !== undefined && c !== false) n.append(c);
  return n;
}

async function api(method, url, body) {
  const res = await fetch(url, {
    method, credentials: "same-origin",
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body ? JSON.stringify(body) : undefined,
  });
  let data = null;
  try { data = await res.json(); } catch { /* not JSON */ }
  if (!res.ok) throw new Error((data && data.error) || `The request failed (${res.status}).`);
  return data;
}

function show(...nodes) { card.replaceChildren(...nodes); }

function done(title, text) {
  show(h("h1", {}, title), h("p", { class: "muted" }, text),
    h("div", { class: "row" }, h("a", { class: "button", href: "/" }, "Sign in")));
}

function form() {
  const err = h("div", { class: "error-text", role: "alert" });
  const user = h("input", { type: "text", id: "user", autocomplete: "username", autocapitalize: "none", spellcheck: "false", maxlength: "32", required: true });
  const pass = h("input", { type: "password", id: "pass", autocomplete: "new-password", required: true });
  const pass2 = h("input", { type: "password", id: "pass2", autocomplete: "new-password", required: true });
  const submit = h("button", { type: "submit" }, "Create account");
  const f = h("form", { onsubmit: async (ev) => {
    ev.preventDefault();
    err.textContent = "";
    const name = user.value.trim().toLowerCase();
    if (!/^[a-z][a-z0-9_-]{0,31}$/.test(name)) { err.textContent = "Use lowercase letters and digits, starting with a letter."; user.focus(); return; }
    if (pass.value.length < 12) { err.textContent = "Use at least 12 characters for the password."; pass.focus(); return; }
    if (pass.value !== pass2.value) { err.textContent = "The two passwords don't match."; pass2.focus(); return; }
    submit.disabled = true; submit.textContent = "Creating…";
    try {
      await api("POST", "/api/setup", { username: name, password: pass.value });
      pass.value = pass2.value = "";
      show(h("h1", {}, "Starting sign-in…"), h("p", { class: "muted" }, "This takes a few seconds."));
      await new Promise((r) => setTimeout(r, 3000));
      done("You're set up", `Sign in as ${name} with the password you just chose.`);
    } catch (e) {
      err.textContent = e.message;
      submit.disabled = false; submit.textContent = "Create account";
    }
  } },
    h("div", { class: "field" }, h("label", { for: "user" }, "User name"), user,
      h("div", { class: "hint" }, "Lowercase, like your first name.")),
    h("div", { class: "field" }, h("label", { for: "pass" }, "Password"), pass,
      h("div", { class: "hint" }, "At least 12 characters. You'll use it every time you open Sidecar.")),
    h("div", { class: "field" }, h("label", { for: "pass2" }, "Type it again"), pass2),
    err, h("div", { class: "row" }, submit));
  show(h("h1", {}, "Welcome to Sidecar"),
    h("p", { class: "muted" }, "Create the account you'll sign in with. Only this computer, plugged into the Sidecar, can do this step."),
    f);
  user.focus();
}

api("GET", "/api/setup").then((s) => {
  if (!s.needed) return done("Already set up", "This Sidecar already has an account.");
  if (!s.allowed_here) {
    return show(h("h1", {}, "Plug in to set up"),
      h("p", { class: "muted" }, "Setup only works from the computer connected to the Sidecar's USB-C port."));
  }
  form();
}).catch((e) => show(h("h1", {}, "Can't check setup"), h("p", { class: "error" }, e.message)));
