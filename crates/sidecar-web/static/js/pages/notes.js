// Notes page: encrypted markdown notes.

import { $, api, errorBox, h, icon, skeleton, timeAgo, toast } from "../core.js";
import { vault, vaultGate } from "../vault.js";

export function renderNotes(main) {
  const page = h("div", { class: "page" });
  main.append(page);
  let editor = null;
  let shown = null; // vault state the page currently shows

  const show = () => {
    // The vault state can be reported twice (refresh, then listener): render once per state.
    if (shown === vault.state) return;
    shown = vault.state;
    if (editor) { editor.destroy(); editor = null; }
    page.replaceChildren();
    if (vault.state !== "unlocked") {
      page.append(vaultGate(show));
    } else {
      editor = notesApp(page);
    }
  };
  const onVault = () => show();

  page.append(skeleton(4));
  vault.refresh().then(show).catch((e) => page.replaceChildren(errorBox(e)));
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
  let mode = "edit";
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
        h("div", { class: "p" }, n.preview ? `${timeAgo(n.updated)} · ${n.preview}` : timeAgo(n.updated))))));
    if (!shown.length) {
      list.append(h("li", { class: "empty", style: undefined },
        h("div", { class: "p" }, q ? "No notes match." : "No notes yet. Start one with New note.")));
    }
  }

  function emptyEditor() {
    editorPane.replaceChildren(h("div", { class: "empty-editor" },
      h("p", {}, notes.length ? "Pick a note, or start a new one." : "Your notes live here, encrypted on the Sidecar."),
      h("button", { type: "button", onclick: createNote }, "New note")));
  }

  const saveState = h("span", { class: "save-state", "aria-live": "polite" });
  const title = h("input", { type: "text", class: "title", placeholder: "Untitled", "aria-label": "Title", maxlength: "200" });
  const body = h("textarea", { class: "body", "aria-label": "Note text", placeholder: "Write in markdown…", spellcheck: "true" });
  const preview = h("div", { class: "prose" });
  const editBtn = h("button", { type: "button", "aria-pressed": "true", onclick: () => setMode("edit") }, "Edit");
  const previewBtn = h("button", { type: "button", "aria-pressed": "false", onclick: () => setMode("preview") }, "Preview");
  const deleteBtn = h("button", { type: "button", class: "danger small", onclick: deleteNote }, "Delete");
  const banner = h("div");

  function editorView() {
    editorPane.replaceChildren(
      h("div", { class: "editor-bar" }, saveState,
        h("div", { class: "segmented", role: "group", "aria-label": "View" }, editBtn, previewBtn), deleteBtn),
      banner, title, mode === "edit" ? body : preview);
  }

  async function setMode(m) {
    mode = m;
    editBtn.setAttribute("aria-pressed", String(m === "edit"));
    previewBtn.setAttribute("aria-pressed", String(m === "preview"));
    if (m === "preview") {
      preview.replaceChildren(h("p", { class: "muted" }, "Rendering…"));
      try {
        const r = await api("POST", "/api/markdown", { text: body.value });
        preview.innerHTML = r.html; // sanitised by the server
        if (!body.value.trim()) preview.replaceChildren(h("p", { class: "muted" }, "Nothing to preview yet."));
      } catch (e) { preview.replaceChildren(errorBox(e)); }
    }
    editorView();
    if (m === "edit") body.focus();
  }

  function markDirty() {
    dirty = true;
    saveState.textContent = "Unsaved changes";
    clearTimeout(saveTimer);
    saveTimer = setTimeout(save, 800);
  }
  title.addEventListener("input", markDirty);
  body.addEventListener("input", markDirty);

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
        h("button", { type: "button", class: "small", onclick: () => { banner.replaceChildren(); load(latest); } }, "Load their version"),
        h("button", { type: "button", class: "ghost small", onclick: () => {
          banner.replaceChildren(); current = latest; dirty = true; save();
        } }, "Keep mine"))));
  }

  function load(n) {
    current = n;
    dirty = false;
    title.value = n.title;
    body.value = n.body;
    saveState.textContent = `Edited ${timeAgo(n.updated)}`;
    banner.replaceChildren();
    editorView();
    renderList();
  }

  async function open(id) {
    if (current && current.id === id) return;
    await save();
    try {
      load(await api("GET", `/api/notes/${id}`));
      setMode(mode);
    } catch (e) { toast(e.message); }
  }

  async function createNote() {
    await save();
    try {
      const n = await api("POST", "/api/notes", { title: "", body: "" });
      notes.unshift({ id: n.id, title: n.title, preview: "", updated: n.updated });
      load(n);
      await setMode("edit");
      title.focus();
    } catch (e) { toast(e.message); }
  }

  async function deleteNote() {
    if (!current) return;
    const name = current.title || "Untitled";
    // Two-step confirm inside the page instead of a browser dialog.
    if (deleteBtn.dataset.armed !== "1") {
      deleteBtn.dataset.armed = "1";
      deleteBtn.textContent = `Delete “${name.length > 24 ? name.slice(0, 24) + "…" : name}”?`;
      setTimeout(() => { deleteBtn.dataset.armed = ""; deleteBtn.textContent = "Delete"; }, 4000);
      return;
    }
    deleteBtn.dataset.armed = "";
    deleteBtn.textContent = "Delete";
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
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("beforeunload", onUnload);
    },
  };
}

function firstLine(body) {
  const line = body.split("\n").map((l) => l.trim().replace(/^[#>*\-\s]+/, "").trim()).find((l) => l) || "";
  return line.length > 120 ? line.slice(0, 120) + "…" : line;
}
