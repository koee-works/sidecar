// First-boot setup page. Creates the sign-in user (and by default the vault, from the same
// password, showing its recovery key once), then sends you to the sign-in page.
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

function show(...nodes) { card.replaceChildren(...nodes.filter(Boolean)); }

function done(title, text) {
  show(h("h1", {}, title), h("p", { class: "muted" }, text),
    h("div", { class: "row" }, h("a", { class: "button", href: "/" }, "Sign in")));
}

/** Shows the new recovery key once; then onDone(). Same layout as the dashboard's. */
function recoveryKeyPanel(key, onDone) {
  const copyBtn = h("button", { type: "button", class: "ghost", onclick: async () => {
    try { await navigator.clipboard.writeText(key); copyBtn.textContent = "Copied"; }
    catch { copyBtn.textContent = "Select the key and copy it"; }
  } }, "Copy");
  const download = () => {
    const text = `Sidecar recovery key\n\n${key}\n\nMade ${new Date().toLocaleString()}.\n` +
      "It opens your Sidecar's notes and files if you forget your password or reset the device.\n" +
      "Keep it somewhere safe and away from the Sidecar.\n";
    const url = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
    const a = h("a", { href: url, download: "sidecar-recovery-key.txt" });
    document.body.append(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  const saved = h("input", { type: "checkbox", id: "rk-saved" });
  const cont = h("button", { type: "button", disabled: true, onclick: onDone }, "Continue");
  saved.addEventListener("change", () => { cont.disabled = !saved.checked; });
  return h("div", { class: "recovery" },
    h("h1", {}, "Save your recovery key"),
    h("p", { class: "muted" }, "Your notes and files are encrypted with your password. If you forget it or reset the Sidecar, this key is the only way back in. Nobody else has a copy."),
    h("p", { class: "recovery-key", "aria-label": "Recovery key" }, key),
    h("div", { class: "row no-print" },
      copyBtn,
      h("button", { type: "button", class: "ghost", onclick: download }, "Download"),
      h("button", { type: "button", class: "ghost", onclick: () => window.print() }, "Print")),
    h("p", { class: "warn-text" }, "Lose both the password and this key, and the data can't be recovered."),
    h("label", { class: "inline no-print", for: "rk-saved" }, saved, "I saved my recovery key somewhere safe"),
    h("div", { class: "row no-print" }, cont));
}

function radio(name, value, checked, title, hint) {
  const id = `${name}-${value}`;
  return h("label", { class: "inline", for: id },
    h("input", { type: "radio", name, id, value, checked }),
    h("span", {}, title, h("span", { class: "hint" }, hint)));
}

/** Country list for the Wi-Fi radio, starting on the browser's own region as a guess. */
function countrySelect(codes) {
  const names = new Intl.DisplayNames(undefined, { type: "region" });
  const guess = (/-([A-Z]{2})\b/.exec(navigator.language) || [])[1];
  const list = codes.map((c) => [c, names.of(c)]).sort((a, b) => a[1].localeCompare(b[1]));
  return h("select", { id: "country" },
    h("option", { value: "", selected: !codes.includes(guess) }, "Choose later (Wi-Fi stays off)"),
    list.map(([c, name]) => h("option", { value: c, selected: c === guess }, name)));
}

function form(status) {
  const err = h("div", { class: "error-text", role: "alert" });
  const user = h("input", { type: "text", id: "user", autocomplete: "username", autocapitalize: "none", spellcheck: "false", maxlength: "32", required: true });
  const pass = h("input", { type: "password", id: "pass", autocomplete: "new-password", required: true });
  const pass2 = h("input", { type: "password", id: "pass2", autocomplete: "new-password", required: true });
  const country = countrySelect(status.wifi_countries);
  const submit = h("button", { type: "submit" }, "Create account");
  const choice = status.vault_exists ? null : h("fieldset", { class: "choice" },
    h("legend", {}, "Protect your data"),
    radio("vault", "account", true, "Use my account password",
      "One password to remember. Recommended."),
    radio("vault", "separate", false, "Use a separate vault passphrase",
      "You'll choose it after you sign in."));
  const f = h("form", { onsubmit: async (ev) => {
    ev.preventDefault();
    err.textContent = "";
    const name = user.value.trim().toLowerCase();
    if (!/^[a-z][a-z0-9_-]{0,31}$/.test(name)) { err.textContent = "Use lowercase letters and digits, starting with a letter."; user.focus(); return; }
    if (pass.value.length < 12) { err.textContent = "Use at least 12 characters for the password."; pass.focus(); return; }
    if (pass.value !== pass2.value) { err.textContent = "The two passwords don't match."; pass2.focus(); return; }
    const vault = choice ? f.querySelector("input[name=vault]:checked").value : undefined;
    submit.disabled = true; submit.textContent = "Creating…";
    try {
      const r = await api("POST", "/api/setup", { username: name, password: pass.value, vault, wifi_country: country.value || undefined });
      pass.value = pass2.value = "";
      const finish = () => finished(name, r.vault);
      if (r.recovery_key) show(recoveryKeyPanel(r.recovery_key, finish));
      else {
        show(h("h1", {}, "Starting sign-in…"), h("p", { class: "muted" }, "This takes a few seconds."));
        await new Promise((res) => setTimeout(res, 3000));
        finish();
      }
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
    h("div", { class: "field" }, h("label", { for: "country" }, "Country you're in"), country,
      h("div", { class: "hint" }, "Turns on Sidecar's Wi-Fi with that country's rules. You can change it later under Network.")),
    choice, err, h("div", { class: "row" }, submit));
  show(h("h1", {}, status.vault_exists ? "Set up Sidecar again" : "Welcome to Sidecar"),
    status.vault_exists ? h("p", { class: "notice" },
      "This Sidecar was reset. Your notes and files are still on it, locked. After you sign in, open them with your recovery key.") : null,
    h("p", { class: "muted" }, "Create the account you'll sign in with. Only this computer, plugged into the Sidecar, can do this step."),
    f);
  user.focus();
}

function finished(name, vault) {
  const next = {
    created: "Your vault unlocks with the same password.",
    exists: "Then open your vault with your recovery key and this new password.",
    later: "You'll set up the vault passphrase after you sign in.",
    failed: "The vault couldn't be created; you can set it up after you sign in.",
  }[vault] || "";
  done("You're set up", `Sign in as ${name} with the password you just chose. ${next}`);
}

api("GET", "/api/setup").then((s) => {
  if (!s.needed) return done("Already set up", "This Sidecar already has an account.");
  if (!s.allowed_here) {
    return show(h("h1", {}, "Plug in to set up"),
      h("p", { class: "muted" }, "Setup only works from the computer connected to the Sidecar's USB-C port."));
  }
  form(s);
}).catch((e) => show(h("h1", {}, "Can't check setup"), h("p", { class: "error" }, e.message)));
