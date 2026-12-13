"use strict";

const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);
const PAGE = 300;

const state = {
  games: [],
  game: null,
  doc: null,
  edits: new Map(),      // Feld-ID → neuer Wert
  fieldNodes: [],        // alle bearbeitbaren/anzeigbaren Blätter (für die Suche)
};

// ---------- Hilfen ----------

function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") e.className = v;
    else if (k === "text") e.textContent = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v !== undefined && v !== null) e.setAttribute(k, v);
  }
  for (const c of children) if (c) e.append(c);
  return e;
}

function setStatus(text) { $("status").textContent = text || ""; }

function size(n) {
  const u = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return (i === 0 ? n : n.toFixed(1)) + " " + u[i];
}

function date(unix) {
  return unix ? new Date(unix * 1000).toLocaleString("de-DE", { dateStyle: "short", timeStyle: "short" }) : "";
}

async function call(cmd, args, busy) {
  if (busy) setStatus(busy);
  try {
    return await invoke(cmd, args);
  } finally {
    if (busy) setStatus("");
  }
}

function errorBox(container, err) {
  container.replaceChildren(el("div", { class: "error", text: String(err) }));
}

// ---------- Tabs ----------

document.querySelectorAll(".tab").forEach((b) =>
  b.addEventListener("click", () => {
    document.querySelectorAll(".tab").forEach((t) => t.classList.toggle("active", t === b));
    document.querySelectorAll(".view").forEach((v) => v.classList.toggle("active", v.id === "tab-" + b.dataset.tab));
    if (b.dataset.tab === "backups") loadBackups();
  })
);

// ---------- Spiele & Dateien ----------

async function loadGames() {
  try {
    state.games = await call("list_games", {}, "Steam-Bibliothek wird gelesen …");
    renderGames();
    const known = $("known-files");
    known.replaceChildren(...state.games.flatMap((g) => g.files.map((f) => el("option", { value: f.path }))));
  } catch (e) {
    errorBox($("game-list"), e);
  }
}

function renderGames() {
  const q = $("game-search").value.trim().toLowerCase();
  const list = $("game-list");
  list.replaceChildren();
  for (const g of state.games) {
    if (q && !g.name.toLowerCase().includes(q)) continue;
    const saves = g.files.filter((f) => f.save_like).length;
    const sub = g.anti_cheat.length ? "Anti-Cheat – nur ansehen" : `${g.engine} · ${saves} Spielstände`;
    const li = el("li", { class: state.game === g ? "active" : "" },
      el("span", { class: "title", text: g.name }),
      el("span", { class: "sub", text: sub }));
    li.addEventListener("click", () => { state.game = g; renderGames(); renderFiles(); });
    list.append(li);
  }
}

function renderFiles() {
  const g = state.game;
  $("files-title").textContent = g ? g.name : "Spielstände";
  const list = $("file-list");
  list.replaceChildren();
  if (!g) return;
  if (!g.files.length) {
    list.append(el("li", { class: "sep", text: "Keine Dateien gefunden. Pfad oben einfügen, falls du den Speicherort kennst." }));
    return;
  }
  let lastGroup = null;
  for (const f of g.files) {
    const group = f.save_like ? "Spielstände" : "Weitere Dateien";
    if (group !== lastGroup) { list.append(el("li", { class: "sep", text: group })); lastGroup = group; }
    const name = f.short.split(/[\\/]/).pop();
    const li = el("li", { title: f.path, class: state.doc && state.doc.path === f.path ? "active" : "" },
      el("span", { class: "title", text: name }),
      el("span", { class: "sub", text: `${size(f.size)} · ${date(f.modified)} · ${f.short}` }));
    li.addEventListener("click", () => openFile(f.path));
    list.append(li);
  }
}

$("game-search").addEventListener("input", renderGames);
$("open-form").addEventListener("submit", (e) => {
  e.preventDefault();
  const p = $("open-path").value.trim();
  if (p) openFile(p);
});

// ---------- Dokument ----------

async function openFile(path) {
  if (state.edits.size && !window.confirm("Ungespeicherte Änderungen verwerfen?")) return;
  try {
    const doc = await call("open_file", { path }, "Datei wird analysiert …");
    if (state.doc) call("close_file", { docId: state.doc.id }).catch(() => {});
    showDoc(doc);
    renderFiles();
  } catch (e) {
    $("doc-empty").hidden = true;
    $("doc").hidden = false;
    $("doc-path").textContent = path;
    errorBox($("tree"), e);
  }
}

function showDoc(doc, banner, keepEdits) {
  state.doc = doc;
  if (!keepEdits) state.edits.clear();
  state.fieldNodes = [];
  collectLeaves(doc.tree, state.fieldNodes);

  $("doc-empty").hidden = true;
  $("doc").hidden = false;
  $("confirm").hidden = true;
  $("doc-path").textContent = doc.path;
  $("doc-chain").textContent = doc.chain;
  $("doc-count").textContent = `${doc.field_count} Werte`;

  const st = $("doc-state");
  const b = $("doc-banner");
  b.hidden = true;
  b.className = "banner";
  if (doc.blocked) {
    st.className = "chip danger"; st.textContent = "gesperrt";
    b.hidden = false; b.classList.add("danger");
    b.textContent = `Gehört zu ${doc.blocked}. Spiele mit Anti-Cheat werden nicht bearbeitet – nur Ansicht.`;
  } else if (doc.writable) {
    st.className = "chip ok"; st.textContent = "bearbeitbar";
  } else if (doc.raw_editable) {
    st.className = "chip warn"; st.textContent = "freie Positionen";
    b.hidden = false;
    b.textContent = `${doc.reason || "Keine Felder erkannt"}. Werte lassen sich trotzdem an einer Position bearbeiten – Stellen findest du über „Vergleichen → Wert finden“.`;
  } else {
    st.className = "chip warn"; st.textContent = "nur lesen";
    b.hidden = false; b.textContent = doc.reason || "Diese Datei kann nicht bearbeitet werden.";
  }
  $("raw-form").hidden = !doc.raw_editable;
  if (banner) {
    b.hidden = false; b.className = "banner ok"; b.textContent = banner;
  } else if (doc.warnings.length && !doc.blocked && doc.writable) {
    b.hidden = false; b.textContent = doc.warnings.join(" · ");
  }
  $("field-search").value = "";
  updateEditCount();
  renderTree();
}

function collectLeaves(node, out) {
  if (!node.children || !node.children.length) {
    if (node.value !== undefined) out.push(node);
    return;
  }
  for (const c of node.children) collectLeaves(c, out);
}

function renderTree() {
  const tree = $("tree");
  tree.replaceChildren();
  const q = $("field-search").value.trim().toLowerCase();
  if (q.length >= 2) {
    const hits = state.fieldNodes.filter((n) => n.path.toLowerCase().includes(q));
    tree.append(el("div", { class: "muted", text: `${hits.length} Treffer${hits.length > PAGE ? ` – die ersten ${PAGE} werden angezeigt` : ""}` }));
    for (const n of hits.slice(0, PAGE)) tree.append(leafLine(n, true));
    return;
  }
  const root = state.doc.tree;
  if (!root.children || !root.children.length) {
    tree.append(el("p", { class: "muted", text: "Keine Werte zum Anzeigen." }));
    return;
  }
  appendChildren(tree, root.children, 0);
}

function appendChildren(container, children, depth) {
  let shown = 0;
  const page = () => {
    const end = Math.min(shown + PAGE, children.length);
    for (; shown < end; shown++) container.append(nodeEl(children[shown], depth));
    if (shown < children.length) {
      const more = el("button", { class: "ghost more", text: `${children.length - shown} weitere anzeigen` });
      more.addEventListener("click", () => { more.remove(); page(); });
      container.append(more);
    }
  };
  page();
}

function nodeEl(node, depth) {
  const hasChildren = node.children && node.children.length;
  if (!hasChildren) return leafLine(node, false);

  const wrap = el("div", { class: "node" });
  const toggle = el("span", { class: "toggle", text: "▸" });
  const label = node.kind === "other" && node.value ? `${node.key}  ${node.value}(…)` : node.key;
  const line = el("div", { class: "line" }, toggle,
    el("span", { class: "key", text: label }),
    el("span", { class: "count", text: `${node.children.length} ${node.kind === "array" ? "Einträge" : "Felder"}` }));
  const box = el("div", { class: "children" });
  box.hidden = true;
  let rendered = false;
  const flip = () => {
    if (!rendered) { appendChildren(box, node.children, depth + 1); rendered = true; }
    box.hidden = !box.hidden;
    toggle.textContent = box.hidden ? "▸" : "▾";
  };
  line.addEventListener("click", flip);
  wrap.append(line, box);
  if (depth === 0 && state.doc.tree.children.length === 1) flip();
  return wrap;
}

const KIND_LABEL = { string: "Text", number: "Zahl", bool: "Ja/Nein", null: "leer", other: "" };

function leafLine(node, flat) {
  const wrap = el("div", { class: "node" });
  const line = el("div", { class: "line" }, el("span", { class: "toggle" }));
  if (flat) {
    line.append(el("span", { class: "key flat-path", text: node.path, title: node.path }));
  } else {
    line.append(el("span", { class: "key", text: node.key, title: node.path }));
  }
  const editable = node.field !== undefined && state.doc.writable;
  if (editable) {
    const original = node.value;
    const input = el("input", { class: "value-input", type: "text", spellcheck: "false" });
    input.value = state.edits.has(node.field) ? state.edits.get(node.field) : original;
    input.classList.toggle("changed", state.edits.has(node.field));
    input.addEventListener("input", () => {
      const v = input.value;
      const valid = validate(node.kind, v);
      input.classList.toggle("invalid", !valid);
      if (v === original) state.edits.delete(node.field);
      else state.edits.set(node.field, v);
      input.classList.toggle("changed", state.edits.has(node.field));
      updateEditCount();
    });
    line.append(input);
  } else {
    line.append(el("span", { class: "value-ro", text: node.value ?? "", title: node.value ?? "" }));
  }
  line.append(el("span", { class: "kind", text: KIND_LABEL[node.kind] ?? "" }));
  wrap.append(line);
  return wrap;
}

function validate(kind, v) {
  const t = v.trim();
  if (kind === "number") return t !== "" && !Number.isNaN(Number(t));
  if (kind === "bool") return ["true", "false", "1", "0", "ja", "nein"].includes(t.toLowerCase());
  return true;
}

function invalidEdits() {
  const byField = new Map(state.fieldNodes.filter((n) => n.field !== undefined).map((n) => [n.field, n]));
  return [...state.edits].filter(([id, v]) => !validate(byField.get(id)?.kind, v));
}

function updateEditCount() {
  const n = state.edits.size;
  $("edit-count").textContent = n ? `${n} Änderung${n === 1 ? "" : "en"}` : "";
  $("btn-save").disabled = !n || !state.doc?.writable;
  $("btn-reset").disabled = !n;
}

$("field-search").addEventListener("input", renderTree);

$("btn-reset").addEventListener("click", () => {
  state.edits.clear();
  updateEditCount();
  $("confirm").hidden = true;
  renderTree();
});

$("btn-save").addEventListener("click", () => {
  const bad = invalidEdits();
  if (bad.length) {
    const b = $("doc-banner");
    b.hidden = false; b.className = "banner danger";
    b.textContent = `${bad.length} Eingabe(n) sind ungültig (rot markiert).`;
    return;
  }
  const byField = new Map(state.fieldNodes.filter((n) => n.field !== undefined).map((n) => [n.field, n]));
  const list = $("confirm-list");
  list.replaceChildren(...[...state.edits].map(([id, v]) => {
    const n = byField.get(id);
    return el("li", {}, el("span", { text: `${n.path}: ` }), el("span", { class: "old", text: n.value }),
      el("span", { text: " → " }), el("span", { class: "new", text: v }));
  }));
  $("confirm").hidden = false;
});

$("btn-cancel").addEventListener("click", () => { $("confirm").hidden = true; });

$("btn-confirm").addEventListener("click", async () => {
  const btn = $("btn-confirm");
  btn.disabled = true;
  try {
    const res = await call("save_file", { docId: state.doc.id, edits: [...state.edits] }, "Wird geprüft und gespeichert …");
    const extra = res.warnings.length ? " · " + res.warnings.join(" · ") : "";
    showDoc(res.doc, `Gespeichert. Backup: ${res.backup}${extra}`);
  } catch (e) {
    $("confirm").hidden = true;
    const b = $("doc-banner");
    b.hidden = false; b.className = "banner danger"; b.textContent = String(e);
  } finally {
    btn.disabled = false;
  }
});

window.addEventListener("beforeunload", (e) => {
  if (state.edits.size) { e.preventDefault(); e.returnValue = ""; }
});

// ---------- Vergleichen ----------

function diffPaths() {
  return { a: $("diff-a").value.trim(), b: $("diff-b").value.trim() };
}

$("btn-diff").addEventListener("click", async () => {
  const { a, b } = diffPaths();
  const out = $("diff-out");
  if (!a || !b) return errorBox(out, "Bitte beide Pfade angeben.");
  try {
    const r = await call("diff_files", { a, b }, "Vergleiche …");
    out.replaceChildren();
    out.append(el("p", { class: "muted", text: `A: ${r.a_chain}  ·  B: ${r.b_chain}` }));
    for (const n of r.notes) out.append(el("div", { class: "note", text: n }));
    if (r.structured) {
      out.append(el("p", { text: `${r.changes.length} geänderte Werte${r.truncated ? " (gekürzt)" : ""}` }));
      const t = el("table", {}, el("tr", {}, el("th", { text: "Wert" }), el("th", { text: "vorher" }), el("th", { text: "nachher" })));
      for (const c of r.changes) {
        t.append(el("tr", {}, el("td", { class: "mono", text: c.path }),
          el("td", { class: "mono old", text: c.old ?? "(neu)" }), el("td", { class: "mono new", text: c.new ?? "(entfernt)" })));
      }
      out.append(t);
    } else {
      out.append(el("p", { text: `${r.regions.length} geänderte Bereiche${r.truncated ? " (gekürzt)" : ""}` }));
      const t = el("table", {}, el("tr", {}, el("th", { text: "Position" }), el("th", { text: "Bytes vorher → nachher" }),
        el("th", { text: "als int32" }), el("th", { text: "als float" })));
      for (const g of r.regions.slice(0, 500)) {
        t.append(el("tr", {},
          el("td", { class: "mono", text: "0x" + g.offset.toString(16).toUpperCase() + ` (${g.len} B)` }),
          el("td", { class: "mono", text: `${g.old_hex} → ${g.new_hex}` }),
          el("td", { class: "mono", text: g.as_i32 ? `${g.as_i32[0]} → ${g.as_i32[1]}` : "" }),
          el("td", { class: "mono", text: g.as_f32 ? `${fmtFloat(g.as_f32[0])} → ${fmtFloat(g.as_f32[1])}` : "" })));
      }
      out.append(t);
    }
  } catch (e) {
    errorBox(out, e);
  }
});

function fmtFloat(x) {
  return Math.abs(x) > 1e9 || (x !== 0 && Math.abs(x) < 1e-6) ? x.toExponential(2) : String(+x.toFixed(4));
}

$("btn-find").addEventListener("click", async () => {
  const { a, b } = diffPaths();
  const out = $("find-out");
  const old = $("fv-old").value.trim(), neu = $("fv-new").value.trim();
  if (!a || !b) return errorBox(out, "Bitte oben beide Pfade angeben.");
  if (!old || !neu) return errorBox(out, "Bitte beide Werte angeben.");
  try {
    const hits = await call("find_value", { a, b, old, new: neu }, "Suche …");
    out.replaceChildren();
    if (!hits.length) {
      out.append(el("div", { class: "note", text: `Keine Stelle gefunden, an der ${old} zu ${neu} wurde. Oft speichern Spiele Werte anders als angezeigt (z. B. ×100 oder als Kommazahl).` }));
      return;
    }
    const t = el("table", {}, el("tr", {}, el("th", { text: "Position" }), el("th", { text: "Typ" }),
      el("th", { text: "vorher → nachher" }), el("th", { text: "Feld" }), el("th", { text: "" })));
    for (const h of hits) {
      const cell = el("td", {});
      if (h.kind !== "Text" && !h.field) {
        const btn = el("button", { text: "In B bearbeiten" });
        btn.addEventListener("click", () => editHit(b, h.offset, h.kind));
        cell.append(btn);
      }
      t.append(el("tr", {},
        el("td", { class: "mono", text: "0x" + h.offset.toString(16).toUpperCase() }),
        el("td", { text: h.kind }),
        el("td", { class: "mono", text: `${h.old} → ${h.new}` }),
        el("td", { class: "mono", text: h.field ?? "–" }), cell));
    }
    out.append(t);
  } catch (e) {
    errorBox(out, e);
  }
});

// ---------- Backups ----------

async function loadBackups() {
  const out = $("backup-out");
  try {
    const list = await call("list_backups", {});
    out.replaceChildren();
    if (!list.length) { out.append(el("p", { class: "muted", text: "Noch keine Backups." })); return; }
    const t = el("table", {}, el("tr", {}, el("th", { text: "Zeitpunkt" }), el("th", { text: "Datei" }),
      el("th", { text: "Größe" }), el("th", { text: "" })));
    for (const b of list) {
      const btn = el("button", { text: "Wiederherstellen" });
      btn.addEventListener("click", async () => {
        if (!window.confirm(`Diesen Stand wiederherstellen?\n${b.original_path}\n\nDer aktuelle Stand wird vorher gesichert.`)) return;
        try {
          const p = await call("restore_backup", { id: b.id }, "Stelle wieder her …");
          setStatus("Wiederhergestellt: " + p);
          loadBackups();
        } catch (e) {
          window.alert(String(e));
        }
      });
      t.append(el("tr", {}, el("td", { text: date(b.created_unix) }), el("td", { class: "mono", text: b.original_path }),
        el("td", { text: size(b.size) }), el("td", {}, btn)));
    }
    out.append(t);
  } catch (e) {
    errorBox(out, e);
  }
}

$("btn-backups-refresh").addEventListener("click", loadBackups);

loadGames();
checkUpdate();

// ---------- Freie Positionen ----------

function parseOffset(text) {
  const t = text.trim().toLowerCase();
  const n = t.startsWith("0x") ? parseInt(t.slice(2), 16) : parseInt(t, 10);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

async function addRaw(offset, kind) {
  try {
    const doc = await call("add_raw_field", { docId: state.doc.id, offset, kind }, "Wert wird hinzugefügt …");
    showDoc(doc, `Wert an Position 0x${offset.toString(16).toUpperCase()} (${kind}) hinzugefügt – oben unter „(Freie Positionen)“.`, true);
  } catch (e) {
    const b = $("doc-banner");
    b.hidden = false; b.className = "banner danger"; b.textContent = String(e);
  }
}

$("raw-form").addEventListener("submit", (e) => {
  e.preventDefault();
  const offset = parseOffset($("raw-offset").value);
  if (offset === null) {
    const b = $("doc-banner");
    b.hidden = false; b.className = "banner danger"; b.textContent = "Bitte eine Position angeben, z. B. 0x2A864 oder 174180.";
    return;
  }
  addRaw(offset, $("raw-type").value);
});

/** Aus der Wertsuche: Spielstand B öffnen und den Treffer als bearbeitbaren Wert hinzufügen. */
async function editHit(path, offset, kind) {
  document.querySelector('.tab[data-tab="edit"]').click();
  if (!state.doc || state.doc.path !== path) {
    await openFile(path);
    if (!state.doc || state.doc.path !== path) return;
  }
  await addRaw(offset, kind);
}

// ---------- Version & Updates ----------

/** "0.1.42" → [0, 1, 42]; "dev" → null */
function versionParts(v) {
  const m = String(v).replace(/^v/, "").match(/^(\d+)\.(\d+)\.(\d+)$/);
  return m ? m.slice(1).map(Number) : null;
}

function newer(a, b) {
  for (let i = 0; i < 3; i++) if (a[i] !== b[i]) return a[i] > b[i];
  return false;
}

async function checkUpdate() {
  let info;
  try { info = await invoke("app_info"); } catch { return; }
  const label = $("version");
  const releases = `https://github.com/${info.repo}/releases`;
  label.textContent = info.version === "dev" ? "Entwicklungsversion" : `v${info.version}`;
  label.title = "Alle Versionen auf GitHub anzeigen";
  label.addEventListener("click", () => invoke("open_download", { url: releases }).catch(() => {}));
  try {
    const res = await fetch(`https://api.github.com/repos/${info.repo}/releases/latest`, { headers: { Accept: "application/vnd.github+json" } });
    if (!res.ok) return;
    const latest = await res.json();
    const mine = versionParts(info.version), theirs = versionParts(latest.tag_name);
    if (!theirs || (mine && !newer(theirs, mine))) return;
    const asset = (latest.assets || []).find((a) => a.name === "Savedecoder.exe");
    const btn = $("update");
    btn.textContent = mine ? `Update ${latest.tag_name} herunterladen` : `Neueste Version ${latest.tag_name} herunterladen`;
    btn.hidden = false;
    btn.addEventListener("click", () => invoke("open_download", { url: asset ? asset.browser_download_url : latest.html_url }).catch((e) => setStatus(String(e))));
  } catch {
    // Offline oder GitHub nicht erreichbar – kein Hinweis nötig.
  }
}
