// Notes page: encrypted markdown notes.

import { $, api, errorBox, h, icon, skeleton, timeAgo, toast } from "../core.js";
import { pageHead } from "../ui.js";
import { vault, vaultGate } from "../vault.js";

export function renderNotes(main) {
  const content = h("div", { class: "notes-content" });
  main.append(h("div", { class: "page notes-page" },
    pageHead("notebook-pen", "Notes", "Write in markdown. Your notes are encrypted on the Sidecar."), content));
  let editor = null;
  let shown = null; // vault state the page currently shows

  const show = () => {
    // The vault state can be reported twice (refresh, then listener): render once per state.
    if (shown === vault.state) return;
    shown = vault.state;
    if (editor) { editor.destroy(); editor = null; }
    content.replaceChildren();
    if (vault.state !== "unlocked") {
      content.append(vaultGate(show));
    } else {
      editor = notesApp(content);
    }
  };
  const onVault = () => show();

  content.append(skeleton(4));
  vault.refresh().then(show).catch((e) => content.replaceChildren(errorBox(e)));
  vault.listeners.add(onVault);
  return async () => {
    vault.listeners.delete(onVault);
    if (editor) { await editor.flush(); editor.destroy(); }
  };
}

function notesApp(root) {
  let notes = [];
  let current = null;     // the note as last saved on the server
  let dirty = false;
  let saving = null;      // promise of the save in flight
  let saveTimer = null;
  let renderTimer = null; // live preview in split view
  let renderSeq = 0;      // drops preview answers that arrive out of order
  let mode = NOTES_VIEWS.includes(localStorage.getItem("sidecar.notes.view")) ? localStorage.getItem("sidecar.notes.view") : "edit";
  let filter = "";

  const search = h("input", { type: "search", placeholder: "Search notes", "aria-label": "Search notes" });
  const newBtn = h("button", { type: "button", class: "small" }, icon("plus"), "New note");
  const list = h("ul", { class: "notes-list", "aria-label": "Notes" });
  const side = h("div", { class: "notes-side" }, h("div", { class: "tools" }, search, newBtn), list);
  const editorPane = h("section", { class: "editor", "aria-label": "Editor" });
  root.append(h("div", { class: "notes" }, side, editorPane));

  function renderList() {
    const q = filter.trim().toLowerCase();
    const shown = q ? notes.filter((n) => (n.title + " " + n.preview).toLowerCase().includes(q)) : notes;
    list.replaceChildren(...shown.map((n) => h("li", {},
      h("button", {
        type: "button", "aria-current": current && current.id === n.id ? "true" : "false",
        onclick: () => open(n.id),
      },
        h("div", { class: "t" }, n.title || "Untitled"),
        h("div", { class: "p" },
          h("span", { class: "when" }, timeAgo(n.updated)),
          n.preview ? h("span", {}, n.preview) : null)))));
    if (!shown.length) {
      list.append(h("li", { class: "empty" },
        h("div", { class: "p" }, q ? "No notes match." : "No notes yet. Start one with New note.")));
    }
  }

  function emptyEditor() {
    editorPane.replaceChildren(h("div", { class: "empty-editor" },
      icon("notebook-pen", "sc-icon--lg"),
      h("p", {}, notes.length ? "Pick a note, or start a new one." : "Your notes live here, encrypted on the Sidecar."),
      h("button", { type: "button", onclick: createNote }, icon("plus"), "New note")));
  }

  const saveState = h("span", { class: "save-state", "aria-live": "polite" });
  const counts = h("span", { class: "counts" });
  const title = h("input", { type: "text", class: "title", placeholder: "Untitled", "aria-label": "Title", maxlength: "200" });
  const body = h("textarea", { class: "body", id: "note-body", "aria-label": "Note text", placeholder: "Write in markdown, or use the toolbar above…", spellcheck: "true" });
  const preview = h("div", { class: "prose", "aria-label": "Preview" });
  const viewBtns = {
    edit: h("button", { type: "button", onclick: () => setMode("edit") }, icon("pencil"), "Edit"),
    split: h("button", { type: "button", class: "split-only", onclick: () => setMode("split") }, icon("columns-2"), "Split"),
    preview: h("button", { type: "button", onclick: () => setMode("preview") }, icon("eye"), "Preview"),
  };
  const deleteBtn = h("button", { type: "button", class: "danger small", onclick: deleteNote }, icon("trash-2"), h("span", {}, "Delete"));
  const banner = h("div");
  const toolbar = formatToolbar(body);
  const panes = h("div", { class: "panes" });

  function editorView() {
    editorPane.dataset.mode = mode;
    panes.replaceChildren(...(mode === "preview" ? [preview] : mode === "split" ? [body, preview] : [body]));
    editorPane.replaceChildren(
      h("div", { class: "editor-bar" }, h("span", { class: "note-status" }, saveState, counts),
        h("div", { class: "segmented", role: "group", "aria-label": "View" }, ...Object.values(viewBtns)), deleteBtn),
      ...[banner, title, mode === "preview" ? null : toolbar.el, panes].filter(Boolean));
  }

  async function renderPreview() {
    const seq = ++renderSeq;
    if (!body.value.trim()) { preview.replaceChildren(h("p", { class: "muted" }, "Nothing to preview yet.")); return; }
    try {
      const r = await api("POST", "/api/markdown", { text: body.value });
      if (seq !== renderSeq) return;
      preview.innerHTML = r.html; // sanitised by the server
      // Task boxes in the preview tick the matching "- [ ]" in the text.
      preview.querySelectorAll('input[type="checkbox"]').forEach((box, i) => {
        box.disabled = false;
        box.setAttribute("aria-label", box.parentElement.textContent.trim() || "Task");
        box.addEventListener("change", () => {
          const next = toggleTask(body.value, i);
          if (next === null) return;
          body.value = next;
          markDirty();
          updateCounts();
        });
      });
    } catch (e) { if (seq === renderSeq) preview.replaceChildren(errorBox(e)); }
  }

  async function setMode(m) {
    mode = m;
    try { localStorage.setItem("sidecar.notes.view", m); } catch { /* ignore */ }
    for (const [k, b] of Object.entries(viewBtns)) b.setAttribute("aria-pressed", String(k === m));
    if (m !== "edit" && !preview.childNodes.length) preview.replaceChildren(h("p", { class: "muted" }, "Rendering…"));
    editorView();
    if (m !== "edit") await renderPreview();
    if (m !== "preview") { body.focus(); toolbar.sync(); }
  }

  function updateCounts() {
    const words = (body.value.match(/[\p{L}\p{N}]+(?:['’-][\p{L}\p{N}]+)*/gu) || []).length;
    counts.textContent = words === 1 ? "1 word" : `${words.toLocaleString()} words`;
  }

  function markDirty() {
    dirty = true;
    saveState.textContent = "Unsaved changes";
    clearTimeout(saveTimer);
    saveTimer = setTimeout(save, 800);
  }
  title.addEventListener("input", markDirty);
  title.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter" && !ev.isComposing) { ev.preventDefault(); if (mode === "preview") setMode("edit"); else body.focus(); }
  });
  body.addEventListener("input", () => {
    markDirty();
    updateCounts();
    if (mode === "split") { clearTimeout(renderTimer); renderTimer = setTimeout(renderPreview, 300); }
  });
  // Split view: keep the preview roughly level with the text being edited.
  body.addEventListener("scroll", () => {
    if (mode !== "split") return;
    const range = body.scrollHeight - body.clientHeight;
    preview.scrollTop = range > 0 ? (body.scrollTop / range) * (preview.scrollHeight - preview.clientHeight) : 0;
  });

  async function save() {
    clearTimeout(saveTimer);
    if (!current || !dirty) return;
    if (saving) { await saving; if (!dirty) return; }
    dirty = false;
    saveState.textContent = "Saving…";
    const payload = { title: title.value, body: body.value, base_updated: current.updated };
    saving = api("PUT", `/api/notes/${current.id}`, payload).then((n) => {
      current = n;
      saveState.textContent = "Saved";
      const i = notes.findIndex((x) => x.id === n.id);
      const summary = { id: n.id, title: n.title, preview: firstLine(n.body), updated: n.updated };
      if (i >= 0) notes.splice(i, 1);
      notes.unshift(summary);
      renderList();
    }).catch((e) => {
      dirty = true;
      if (e.status === 409) showConflict(e.body.note);
      else if (e.status === 423) saveState.textContent = "Vault locked. Changes not saved.";
      else { saveState.textContent = "Not saved"; toast(e.message); }
    }).finally(() => { saving = null; });
    await saving;
  }

  function showConflict(latest) {
    saveState.textContent = "Not saved";
    banner.replaceChildren(h("div", { class: "banner", role: "alert" },
      "This note was changed in another window since you opened it.",
      h("div", { class: "row" },
        h("button", { type: "button", class: "small", onclick: () => { banner.replaceChildren(); load(latest); setMode(mode); } }, icon("download"), "Load their version"),
        h("button", { type: "button", class: "ghost small", onclick: () => {
          banner.replaceChildren(); current = latest; dirty = true; save();
        } }, icon("check"), "Keep mine"))));
  }

  function load(n) {
    current = n;
    dirty = false;
    title.value = n.title;
    body.value = n.body;
    saveState.textContent = `Edited ${timeAgo(n.updated)}`;
    updateCounts();
    preview.replaceChildren();
    banner.replaceChildren();
    editorView();
    renderList();
  }

  async function open(id) {
    if (current && current.id === id) return;
    await save();
    try {
      load(await api("GET", `/api/notes/${id}`));
      await setMode(mode);
    } catch (e) { toast(e.message); }
  }

  async function createNote() {
    await save();
    try {
      const n = await api("POST", "/api/notes", { title: "", body: "" });
      notes.unshift({ id: n.id, title: n.title, preview: "", updated: n.updated });
      load(n);
      await setMode(mode === "preview" ? "edit" : mode);
      title.focus();
    } catch (e) { toast(e.message); }
  }

  async function deleteNote() {
    if (!current) return;
    const name = current.title || "Untitled";
    const label = deleteBtn.querySelector("span");
    // Two-step confirm inside the page instead of a browser dialog.
    if (deleteBtn.dataset.armed !== "1") {
      deleteBtn.dataset.armed = "1";
      label.textContent = `Delete “${name.length > 24 ? name.slice(0, 24) + "…" : name}”?`;
      setTimeout(() => { deleteBtn.dataset.armed = ""; label.textContent = "Delete"; }, 4000);
      return;
    }
    deleteBtn.dataset.armed = "";
    label.textContent = "Delete";
    clearTimeout(saveTimer);
    dirty = false;
    try {
      await api("DELETE", `/api/notes/${current.id}`);
      notes = notes.filter((n) => n.id !== current.id);
      current = null;
      renderList();
      emptyEditor();
      toast(`Deleted “${name}”.`);
    } catch (e) { toast(e.message); }
  }

  newBtn.addEventListener("click", createNote);
  search.addEventListener("input", () => { filter = search.value; renderList(); });

  const onKey = (ev) => {
    if ((ev.ctrlKey || ev.metaKey) && ev.key.toLowerCase() === "s") { ev.preventDefault(); save(); }
  };
  const onUnload = (ev) => { if (dirty) { save(); ev.preventDefault(); } };
  document.addEventListener("keydown", onKey);
  window.addEventListener("beforeunload", onUnload);

  list.append(h("li", {}, skeleton(3)));
  emptyEditor();
  api("GET", "/api/notes").then((r) => {
    notes = r.notes;
    renderList();
    emptyEditor();
    if (notes.length) open(notes[0].id);
  }).catch((e) => { list.replaceChildren(h("li", {}, errorBox(e))); });

  return {
    flush: save,
    destroy() {
      clearTimeout(saveTimer);
      clearTimeout(renderTimer);
      toolbar.destroy();
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("beforeunload", onUnload);
    },
  };
}

function firstLine(body) {
  // Keep in step with preview() in src/notes.rs.
  const line = body.split("\n").map(previewLine).find((l) => l) || "";
  return line.length > 120 ? line.slice(0, 120) + "…" : line;
}

function previewLine(raw) {
  const l = raw.trim();
  if (/^(```|~~~)/.test(l) || /^[-*_|:=\s]+$/.test(l)) return ""; // fences, rules, table rules
  return l.replace(/^[#>\s]+/, "")
    .replace(/^(?:[-*+]|\d+[.)])\s+/, "")
    .replace(/^\[[ xX]\]\s+/, "")
    .replace(/\*\*|__|~~|`/g, "")
    .trim();
}

// ------------------------------------------------------------------ notes: formatting
//
// The toolbar and shortcuts edit the markdown text directly, so the note stays plain
// markdown. Each command is a pure function of (text, selection start, selection end) that
// returns one replacement { from, to, text, selStart, selEnd }; applyEdit() makes it through
// the browser's own editing so Ctrl+Z still undoes it.

const NOTES_VIEWS = ["edit", "split", "preview"];
const IS_MAC = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
const LIST_RE = /^(\s*)((?:[-*+]|(\d+)([.)]))\s+)(\[[ xX]\]\s+)?/;

/** Shortcut text for tooltips, e.g. "Ctrl+B" or "⌘B". */
function keyLabel(k) {
  if (!k) return "";
  return IS_MAC
    ? k.replace("Mod+", "⌘").replace("Shift+", "⇧").replace("Alt+", "⌥")
    : k.replace("Mod+", "Ctrl+");
}

const FORMAT_COMMANDS = [
  { id: "h1", icon: "heading-1", label: "Heading 1", key: "Mod+Alt+1", code: "Digit1", run: (v, s, e) => fmtHeading(v, s, e, 1) },
  { id: "h2", icon: "heading-2", label: "Heading 2", key: "Mod+Alt+2", code: "Digit2", run: (v, s, e) => fmtHeading(v, s, e, 2) },
  { id: "h3", icon: "heading-3", label: "Heading 3", key: "Mod+Alt+3", code: "Digit3", run: (v, s, e) => fmtHeading(v, s, e, 3) },
  null,
  { id: "bold", icon: "bold", label: "Bold", key: "Mod+B", code: "KeyB", run: (v, s, e) => fmtWrap(v, s, e, "**") },
  { id: "italic", icon: "italic", label: "Italic", key: "Mod+I", code: "KeyI", run: (v, s, e) => fmtWrap(v, s, e, "_") },
  { id: "strike", icon: "strikethrough", label: "Strikethrough", key: "Mod+Shift+X", code: "KeyX", run: (v, s, e) => fmtWrap(v, s, e, "~~") },
  { id: "code", icon: "code", label: "Inline code", key: "Mod+E", code: "KeyE", run: (v, s, e) => fmtWrap(v, s, e, "`") },
  { id: "link", icon: "link", label: "Link", key: "Mod+K", code: "KeyK", run: fmtLink },
  null,
  { id: "ul", icon: "list", label: "Bulleted list", key: "Mod+Shift+8", code: "Digit8", run: (v, s, e) => fmtList(v, s, e, "ul") },
  { id: "ol", icon: "list-ordered", label: "Numbered list", key: "Mod+Shift+7", code: "Digit7", run: (v, s, e) => fmtList(v, s, e, "ol") },
  { id: "task", icon: "list-todo", label: "Checklist", key: "Mod+Shift+9", code: "Digit9", run: (v, s, e) => fmtList(v, s, e, "task") },
  { id: "quote", icon: "text-quote", label: "Quote", key: "Mod+Shift+.", code: "Period", run: fmtQuote },
  null,
  { id: "codeblock", icon: "square-code", label: "Code block", run: fmtCodeBlock },
  { id: "table", icon: "table", label: "Table", run: fmtTable },
  { id: "rule", icon: "minus", label: "Divider", run: fmtRule },
];

/** The formatting toolbar for a textarea, plus its keyboard shortcuts and list editing. */
function formatToolbar(ta) {
  const buttons = [];
  const el = h("div", { class: "format-bar", role: "toolbar", "aria-label": "Formatting", "aria-controls": ta.id || null });
  let group = h("div", { class: "group" });
  el.append(group);
  for (const cmd of FORMAT_COMMANDS) {
    if (!cmd) { group = h("div", { class: "group" }); el.append(group); continue; }
    const tip = cmd.key ? `${cmd.label} (${keyLabel(cmd.key)})` : cmd.label;
    const b = h("button", {
      type: "button", class: "sc-btn sc-btn--icon sc-btn--sm", title: tip, "aria-label": cmd.label,
      "aria-keyshortcuts": cmd.key ? cmd.key.replace("Mod", IS_MAC ? "Meta" : "Control") : null,
      "aria-pressed": cmd.id === "codeblock" || cmd.id === "table" || cmd.id === "rule" ? null : "false",
      tabindex: buttons.length ? "-1" : "0",
      // Keep the text selection: a click shouldn't move focus off the textarea first.
      onmousedown: (ev) => ev.preventDefault(),
      onclick: () => run(cmd),
    }, icon(cmd.icon));
    b.dataset.cmd = cmd.id;
    buttons.push(b);
    group.append(b);
  }

  // One tab stop for the whole toolbar; arrow keys move along it.
  el.addEventListener("keydown", (ev) => {
    const i = buttons.indexOf(document.activeElement);
    if (i < 0) return;
    const to = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: buttons.length - 1 }[ev.key];
    if (to === undefined) return;
    ev.preventDefault();
    const j = (to + buttons.length) % buttons.length;
    buttons[i].tabIndex = -1;
    buttons[j].tabIndex = 0;
    buttons[j].focus();
  });

  function run(cmd) {
    applyEdit(ta, cmd.run(ta.value, ta.selectionStart, ta.selectionEnd));
    sync();
  }

  function sync() {
    const active = formatState(ta.value, ta.selectionStart, ta.selectionEnd);
    for (const b of buttons) if (b.hasAttribute("aria-pressed")) b.setAttribute("aria-pressed", String(active.has(b.dataset.cmd)));
  }

  ta.addEventListener("keydown", (ev) => {
    if (ev.isComposing) return;
    const mod = IS_MAC ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey;
    if (mod && !ev.getModifierState("AltGraph")) {
      const cmd = FORMAT_COMMANDS.find((c) => c && c.key && c.code === ev.code &&
        c.key.includes("Shift+") === ev.shiftKey && c.key.includes("Alt+") === ev.altKey);
      if (cmd) { ev.preventDefault(); run(cmd); }
      return;
    }
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    let edit = null;
    if (ev.key === "Enter" && !ev.shiftKey) edit = continueList(ta.value, ta.selectionStart, ta.selectionEnd);
    else if (ev.key === "Tab") edit = indentList(ta.value, ta.selectionStart, ta.selectionEnd, ev.shiftKey);
    if (edit) { ev.preventDefault(); applyEdit(ta, edit); sync(); }
  });

  // Pasting a web address over selected words makes them a link.
  ta.addEventListener("paste", (ev) => {
    const url = (ev.clipboardData && ev.clipboardData.getData("text/plain") || "").trim();
    const s = ta.selectionStart, e = ta.selectionEnd;
    const sel = ta.value.slice(s, e);
    if (s === e || sel.includes("\n") || !/^https?:\/\/\S+$/i.test(url) || /^https?:\/\//i.test(sel)) return;
    ev.preventDefault();
    const text = `[${sel}](${url})`;
    applyEdit(ta, { from: s, to: e, text, selStart: s + text.length, selEnd: s + text.length });
  });

  const onSelection = () => { if (document.activeElement === ta) sync(); };
  document.addEventListener("selectionchange", onSelection);
  ta.addEventListener("input", sync);

  return { el, sync, destroy() { document.removeEventListener("selectionchange", onSelection); } };
}

/** Replaces text through the browser's editing commands so the change can be undone. */
function applyEdit(ta, edit) {
  if (!edit) return;
  const want = ta.value.slice(0, edit.from) + edit.text + ta.value.slice(edit.to);
  ta.focus();
  ta.setSelectionRange(edit.from, edit.to);
  let ok = false;
  try {
    ok = edit.text ? document.execCommand("insertText", false, edit.text)
      : edit.from === edit.to || document.execCommand("delete", false);
  } catch { ok = false; }
  if (!ok || ta.value !== want) {
    ta.value = want; // no undo for this one, but the text is right
    ta.dispatchEvent(new Event("input", { bubbles: true }));
  }
  ta.setSelectionRange(edit.selStart, edit.selEnd);
}

/** Start and end of the whole lines the selection touches. */
function lineSpan(v, s, e) {
  const from = v.lastIndexOf("\n", s - 1) + 1;
  // A selection that ends right after a newline doesn't take in the next line.
  const endAt = e > s && v[e - 1] === "\n" ? e - 1 : e;
  const nl = v.indexOf("\n", endAt);
  return { from, to: nl < 0 ? v.length : nl };
}

/** Rewrites each selected line with fn(line, index); keeps the caret on its text. */
function mapLines(v, s, e, fn) {
  const { from, to } = lineSpan(v, s, e);
  const before = v.slice(from, to).split("\n");
  const after = before.map(fn);
  const text = after.join("\n");
  if (s === e && before.length === 1) {
    // Keep the caret next to the same character, or at the start of the text if it was in the marker.
    const shift = after[0].length - before[0].length;
    const caret = Math.max(from + linePrefixLen(after[0]), s + shift);
    return { from, to, text, selStart: Math.min(caret, from + text.length), selEnd: Math.min(caret, from + text.length) };
  }
  return { from, to, text, selStart: from, selEnd: from + text.length };
}

function linePrefixLen(line) {
  const m = line.match(/^(\s*(?:#{1,6}\s+|>\s?)?)/);
  const l = line.match(LIST_RE);
  return Math.max(m ? m[0].length : 0, l ? l[0].length : 0);
}

function fmtHeading(v, s, e, level) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  const all = lines.every((l) => new RegExp(`^#{${level}}\\s`).test(l));
  return mapLines(v, s, e, (l) => {
    const text = l.replace(/^#{1,6}\s+/, "");
    return all ? text : `${"#".repeat(level)} ${text}`;
  });
}

function listKind(line) {
  const m = line.match(LIST_RE);
  if (!m) return null;
  return m[5] ? "task" : m[3] ? "ol" : "ul";
}

function fmtList(v, s, e, kind) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  const filled = lines.filter((l) => l.trim());
  const all = filled.length > 0 && filled.every((l) => listKind(l) === kind);
  let n = 0;
  return mapLines(v, s, e, (l) => {
    if (!l.trim() && lines.length > 1) return l;
    const m = l.match(LIST_RE);
    const indent = m ? m[1] : l.match(/^\s*/)[0];
    const text = (m ? l.slice(m[0].length) : l.slice(indent.length)).replace(/^>\s?/, "");
    if (all) return indent + text;
    n += 1;
    return indent + (kind === "ol" ? `${n}. ` : kind === "task" ? "- [ ] " : "- ") + text;
  });
}

function fmtQuote(v, s, e) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  const all = lines.every((l) => /^>/.test(l) || (!l.trim() && lines.length > 1));
  return mapLines(v, s, e, (l) => (all ? l.replace(/^>\s?/, "") : `> ${l}`));
}

/** Bold, italic, strikethrough and inline code: wraps the selection or the word at the caret, or unwraps it. */
function fmtWrap(v, s, e, mark) {
  const m = mark.length;
  if (mark === "`" && v.slice(s, e).includes("\n")) return fmtCodeBlock(v, s, e);
  // Already wrapped, inside or just outside the selection: unwrap.
  const sel = v.slice(s, e);
  if (sel.length >= 2 * m && sel.startsWith(mark) && sel.endsWith(mark)) {
    const inner = sel.slice(m, -m);
    return { from: s, to: e, text: inner, selStart: s, selEnd: s + inner.length };
  }
  if (v.slice(s - m, s) === mark && v.slice(e, e + m) === mark && !(mark === "_" && v.slice(s - 2, s) === "__")) {
    return { from: s - m, to: e + m, text: sel, selStart: s - m, selEnd: e - m };
  }
  // No selection: take the word around the caret, if there is one.
  if (s === e) {
    const w = wordAt(v, s);
    if (w.from < w.to) {
      const word = v.slice(w.from, w.to);
      return { from: w.from, to: w.to, text: mark + word + mark, selStart: s + m, selEnd: s + m };
    }
    return { from: s, to: e, text: mark + mark, selStart: s + m, selEnd: s + m };
  }
  // Markdown ignores markers next to spaces, so leave the spaces outside.
  const lead = sel.match(/^\s*/)[0].length;
  const trail = sel.match(/\s*$/)[0].length;
  const core = sel.slice(lead, sel.length - trail);
  if (!core) return { from: s, to: e, text: sel + mark + mark, selStart: e + m, selEnd: e + m };
  const text = sel.slice(0, lead) + mark + core + mark + sel.slice(sel.length - trail);
  return { from: s, to: e, text, selStart: s + lead + m, selEnd: s + lead + m + core.length };
}

function wordAt(v, i) {
  const isWord = (c) => c !== undefined && /[\p{L}\p{N}_'’-]/u.test(c);
  let from = i, to = i;
  while (from > 0 && isWord(v[from - 1])) from--;
  while (to < v.length && isWord(v[to])) to++;
  return { from, to };
}

function fmtLink(v, s, e) {
  const sel = v.slice(s, e);
  if (/^(https?:\/\/|mailto:)\S+$/i.test(sel.trim())) {
    const text = `[](${sel.trim()})`;
    return { from: s, to: e, text, selStart: s + 1, selEnd: s + 1 };
  }
  const label = sel || "link text";
  const text = `[${label}](https://)`;
  // With words selected, select the address to type over; otherwise select the placeholder words.
  return sel
    ? { from: s, to: e, text, selStart: s + label.length + 3, selEnd: s + text.length - 1 }
    : { from: s, to: e, text, selStart: s + 1, selEnd: s + 1 + label.length };
}

/** Text to put before an inserted block so it starts on a line of its own (blank line first if asked). */
function blockLead(v, s, blank) {
  if (s === 0) return "";
  if (blank) return v.slice(Math.max(0, s - 2), s) === "\n\n" ? "" : v[s - 1] === "\n" ? "\n" : "\n\n";
  return v[s - 1] === "\n" ? "" : "\n";
}

function fmtCodeBlock(v, s, e) {
  const sel = v.slice(s, e);
  const lead = blockLead(v, s, false);
  const tail = e < v.length && v[e] !== "\n" ? "\n" : "";
  const fenced = sel.match(/^```[^\n]*\n([\s\S]*)\n```$/);
  if (fenced) return { from: s, to: e, text: fenced[1], selStart: s, selEnd: s + fenced[1].length };
  const inner = sel.replace(/\n$/, "");
  const text = `${lead}\`\`\`\n${inner}\n\`\`\`${tail}`;
  const at = s + lead.length + 4;
  return { from: s, to: e, text, selStart: at, selEnd: at + inner.length };
}

function fmtTable(v, s, e) {
  const lead = blockLead(v, s, true);
  const tail = e < v.length && v[e] !== "\n" ? "\n\n" : "\n";
  const text = `${lead}| Column | Column |\n| ------ | ------ |\n|        |        |${tail}`;
  const at = s + lead.length + 2;
  return { from: s, to: e, text, selStart: at, selEnd: at + 6 };
}

function fmtRule(v, s, e) {
  // A blank line first, or "---" would turn the line above into a heading.
  const lead = blockLead(v, s, true);
  const text = `${lead}---\n\n`;
  return { from: s, to: e, text, selStart: s + text.length, selEnd: s + text.length };
}

/** Enter in a list item starts the next item; Enter on an empty item ends the list. */
function continueList(v, s, e) {
  const from = v.lastIndexOf("\n", s - 1) + 1;
  const nl = v.indexOf("\n", s);
  const line = v.slice(from, nl < 0 ? v.length : nl);
  const quote = line.match(/^(\s*>\s?)/);
  const m = line.match(LIST_RE);
  const prefix = m ? m[0] : quote ? quote[0] : null;
  if (!prefix || s - from < prefix.length) return null;
  if (!line.slice(prefix.length).trim() && s === e) {
    // Empty item: drop the marker and leave the list.
    return { from, to: from + line.length, text: "", selStart: from, selEnd: from };
  }
  let next = prefix;
  if (m) {
    const marker = m[3] ? `${Number(m[3]) + 1}${m[4]} ` : m[2].trimEnd() + " ";
    next = m[1] + marker + (m[5] ? "[ ] " : "");
  }
  const text = "\n" + next;
  return { from: s, to: e, text, selStart: s + text.length, selEnd: s + text.length };
}

/** Tab and Shift+Tab nest and un-nest list items. Elsewhere Tab moves focus as usual. */
function indentList(v, s, e, out) {
  const { from, to } = lineSpan(v, s, e);
  const lines = v.slice(from, to).split("\n");
  if (!lines.some((l) => LIST_RE.test(l))) return null;
  // Nest under the item above: indent to where its text starts (2 for "- ", 3 for "1. ").
  const above = v.slice(0, Math.max(0, from - 1)).split("\n").reverse().find((l) => LIST_RE.test(l));
  const am = above && above.match(LIST_RE);
  const unit = am ? Math.max(2, am[2].length) : 2;
  return mapLines(v, s, e, (l) => {
    if (!LIST_RE.test(l)) return l;
    // A nested numbered item starts its own count.
    if (!out) return " ".repeat(unit) + l.replace(/^(\s*)\d+([.)])/, "$11$2");
    const lead = l.match(/^ */)[0].length;
    return l.slice(Math.min(lead, unit));
  });
}

/** Which toolbar buttons show as on for the current selection. */
function formatState(v, s, e) {
  const on = new Set();
  const line = v.slice(v.lastIndexOf("\n", s - 1) + 1).split("\n")[0];
  const hm = line.match(/^(#{1,3})\s/);
  if (hm) on.add(`h${hm[1].length}`);
  const kind = listKind(line);
  if (kind) on.add(kind);
  if (/^\s*>/.test(line)) on.add("quote");
  for (const [id, mark] of [["bold", "**"], ["italic", "_"], ["strike", "~~"], ["code", "`"]]) {
    if (inlineWrapped(v, s, e, mark)) on.add(id);
  }
  if (/\[[^\]\n]*$/.test(v.slice(Math.max(0, s - 200), s)) && /^[^[\n]*\]\([^)\n]*\)/.test(v.slice(s, s + 400))) on.add("link");
  return on;
}

/** Is the selection (or caret) inside a pair of `mark`s on the same line? */
function inlineWrapped(v, s, e, mark) {
  const ls = v.lastIndexOf("\n", s - 1) + 1;
  const le = v.indexOf("\n", e) < 0 ? v.length : v.indexOf("\n", e);
  const before = v.slice(ls, s);
  const after = v.slice(e, le);
  const count = (t) => {
    // "**" counts as bold, not as two italics; skip ** when looking for _.
    if (mark === "_") return (t.replace(/__/g, "").match(/(^|[^\p{L}\p{N}])_|_(?=[^\p{L}\p{N}]|$)/gu) || []).length;
    return t.split(mark).length - 1;
  };
  return count(before) % 2 === 1 && count(after) >= 1;
}

/** Ticks or unticks the n-th task item ("- [ ]") in the text, skipping code blocks. */
function toggleTask(v, n) {
  const lines = v.split("\n");
  let fence = null, seen = -1;
  for (let i = 0; i < lines.length; i++) {
    const f = lines[i].match(/^\s*(```|~~~)/);
    if (f) { fence = fence === null ? f[1] : fence === f[1] ? null : fence; continue; }
    if (fence) continue;
    const m = lines[i].match(LIST_RE);
    if (!m || !m[5]) continue;
    if (++seen !== n) continue;
    const at = m[1].length + m[2].length;
    const box = /x/i.test(m[5]) ? "[ ]" : "[x]";
    lines[i] = lines[i].slice(0, at) + box + lines[i].slice(at + 3);
    return lines.join("\n");
  }
  return null;
}
