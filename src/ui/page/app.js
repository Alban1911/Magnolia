const POWER_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/></svg>';
const SPIN_SVG = '<svg class="spin" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-6.219-8.56"/></svg>';
const SUN_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>';
const MOON_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>';
const WARN_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>';
const GEAR_SVG = document.querySelector('#settingsBtn svg').outerHTML;
const TRASH_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/></svg>';

let state = null;
let activeFilter = 'all';
let localProblems = []; // { text, details } of what this page asked for
let localImporting = false;
let localPicking = false;
let deleteTarget = null;
let checkingContainers = false; // asked for in the settings
let renderedGridKey = '';
const rendered = {}; // what `banners` and `messages` show
const dismissed = new Set(); // texts the user dismissed
const pendingToggles = new Map(); // modId -> { enabled, seq }
let toggleSeq = 0;

// What the window calls (window.rs).
window.magnolia = {};

// Window: the page has the buttons and edges of its window. Without one (`window.ipc`), it is a plain page.
if (window.ipc) {
  const ask = (what) => window.ipc.postMessage(what);
  document.documentElement.classList.add('app');
  document.querySelectorAll('[data-window]').forEach(b => { b.onclick = () => { b.blur(); ask(b.dataset.window); }; });
  document.querySelectorAll('[data-edge]').forEach(d => {
    d.onmousedown = (e) => { if (e.button === 0) { e.preventDefault(); ask('resize:' + d.dataset.edge); } };
  });
  // The title bar where WebView2 is too old for `app-region` (before 123). Newer ones move the window
  // themselves and the page never sees this.
  document.querySelector('header').onmousedown = (e) => {
    if (e.button === 0 && !e.target.closest('button')) { e.preventDefault(); ask(e.detail === 2 ? 'maximize' : 'move'); }
  };
  window.magnolia.maximized = (on) => {
    document.documentElement.classList.toggle('maximized', on);
    const b = document.querySelector('[data-window="maximize"]');
    b.title = on ? 'Restore' : 'Maximize';
    b.setAttribute('aria-label', b.title);
  };
  ask('ready');
}

// Theme: light unless the dark one was chosen.
function showTheme(dark) {
  document.documentElement.classList.toggle('dark', dark);
  document.getElementById('themeBtn').innerHTML = dark ? SUN_SVG : MOON_SVG;
}
document.getElementById('themeBtn').onclick = () => {
  const dark = !document.documentElement.classList.contains('dark');
  localStorage.setItem('magnolia-theme', dark ? 'dark' : 'light');
  showTheme(dark);
};
showTheme(localStorage.getItem('magnolia-theme') === 'dark');

function fmtMb(bytes) {
  return (bytes / 1048576).toFixed(1) + ' MB';
}
function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}
const categories = () => state?.categories || [];
const catLabel = (cat) => categories().find(c => c.key === cat)?.label || '';
const categoryOptions = (chosen) => categories()
  .map(c => `<option value="${esc(c.key)}"${c.key === chosen ? ' selected' : ''}>${esc(c.label)}</option>`).join('');

// Per-launch token the server put in this page; every API request carries it.
const API_TOKEN = document.querySelector('meta[name="magnolia-token"]')?.content || '';
async function api(method, url, body) {
  const opts = { method, headers: { 'X-Magnolia-Token': API_TOKEN } };
  if (body !== undefined) {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  const res = await fetch(url, opts);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const why = data.error || ('HTTP ' + res.status);
    throw new Error(why[0].toUpperCase() + why.slice(1));
  }
  return data;
}

function applyPendingToggles(s) {
  if (!s || !Array.isArray(s.mods) || pendingToggles.size === 0) return s;
  for (const m of s.mods) {
    const p = pendingToggles.get(m.id);
    if (p !== undefined) m.enabled = p.enabled;
  }
  return s;
}

let pollTimer = null;
let asking = 0; // requests of `ask` under way
let answers = 0; // counts them, sent and answered
async function refresh() {
  const before = answers;
  try {
    if (!asking && !document.hidden) {
      const s = await api('GET', '/api/state');
      // Something was asked for meanwhile: its answer is newer.
      if (before === answers) {
        state = applyPendingToggles(s);
        render();
      }
    }
  } catch (e) {
    // Asked again soon.
  }
  follow();
}

// Ask again: soon while a job runs, now and then otherwise (mods are checked in the background, and
// League starts and ends).
function follow() {
  clearTimeout(pollTimer);
  pollTimer = setTimeout(refresh, state?.job?.running ? 450 : 3000);
}

// Ask the server for something, and show the state it answers with. Throws when it refused.
async function ask(url, body) {
  asking += 1;
  answers += 1;
  try {
    const res = await api('POST', url, body);
    state = applyPendingToggles(res);
    return res;
  } finally {
    asking -= 1;
    answers += 1;
    render();
    follow();
  }
}

// `ask`, with a refusal shown in the element `errorId` of a dialog, or else on the page. True when it
// was done.
async function act(url, body, errorId) {
  const inDialog = errorId && document.getElementById(errorId);
  if (inDialog) inDialog.textContent = '';
  else localProblems = [];
  try {
    await ask(url, body);
    return true;
  } catch (e) {
    if (inDialog) inDialog.textContent = e.message;
    else fail(e.message);
    return false;
  }
}

function fail(text) {
  localProblems = [{ text, details: '' }];
  render();
}

let toastTimer = null;
function toast(text) {
  const el = document.getElementById('toast');
  el.textContent = text;
  el.classList.add('open');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('open'), 5000);
}

// Dialogs: one at a time. What is behind can't be reached, with the keyboard either.
let dialog = null;
let focusBefore = null;
function openDialog(id, focus) {
  closeDialog();
  focusBefore = document.activeElement;
  dialog = document.getElementById(id);
  dialog.querySelectorAll('.error').forEach(e => { e.textContent = ''; });
  dialog.classList.add('open');
  blockBehind();
  (focus || dialog.querySelector('.modal')).focus();
}
function closeDialog() {
  if (!dialog) return;
  dialog.classList.remove('open');
  dialog = null;
  blockBehind();
  focusBefore?.focus();
}
function blockBehind() {
  const blocked = localImporting || !!dialog;
  document.querySelector('header').inert = blocked;
  document.querySelector('.page').inert = blocked;
}
document.querySelectorAll('[data-close]').forEach(b => { b.onclick = closeDialog; });
window.addEventListener('keydown', (e) => { if (e.key === 'Escape') closeDialog(); });
// A click beside a dialog closes it: pressed and released there, not a selection that ends there.
let pressed = null;
window.addEventListener('mousedown', (e) => { pressed = e.target; });
window.addEventListener('mouseup', (e) => {
  if (dialog && e.button === 0 && pressed === dialog && e.target === dialog) closeDialog();
});

function render() {
  if (!state) return;
  const mods = state.mods || [];
  const totalEnabled = mods.filter(m => m.enabled).length;
  const activeCount = state.active_count || 0;
  const patcherOn = !!state.patcher_active;
  const jobRunning = !!state.job?.running;

  // Single color-coded Start / Stop / Syncing Patcher button
  const patcherBtn = document.getElementById('patcherBtn');
  const patcherIcon = document.getElementById('patcherIconWrap');
  const patcherText = document.getElementById('patcherBtnText');
  patcherBtn.disabled = localImporting || state.league_running || jobRunning;
  const wantedIcon = jobRunning ? 'spin' : 'power';
  if (patcherIcon.dataset.icon !== wantedIcon) {
    patcherIcon.dataset.icon = wantedIcon;
    patcherIcon.innerHTML = jobRunning ? SPIN_SVG : POWER_SVG;
  }
  if (jobRunning) {
    patcherBtn.className = 'btn btn-patcher-busy';
    patcherText.textContent = state.job.step || 'Syncing…';
  } else if (patcherOn) {
    patcherBtn.className = 'btn btn-patcher-on';
    patcherText.textContent = activeCount > 0 ? `Patcher ON (${activeCount})` : 'Patcher ON';
    patcherBtn.title = 'Click to stop patcher and restore stock League files';
  } else {
    patcherBtn.className = 'btn btn-primary';
    patcherText.textContent = 'Start Patcher';
    patcherBtn.title = 'Start live patcher and apply enabled mods';
  }

  // Disable all button in toolbar
  const disableAllBtn = document.getElementById('disableAllBtn');
  disableAllBtn.style.display = totalEnabled > 0 ? 'inline-flex' : 'none';
  disableAllBtn.disabled = localImporting || (patcherOn && state.league_running);

  // Banners
  const banners = [];
  // Applied mods that are not safe in a game mode the user does not play: always shown while
  // they are applied (not dismissible).
  const modeWarnings = state.mode_warnings || [];
  if (modeWarnings.length) {
    const modes = (state.unsafe_modes || []).join(' or ') || 'the game modes you don\'t play';
    const items = modeWarnings.map(w => `<li>${esc(w)}</li>`).join('');
    banners.push(`<div class="banner banner-mode"><div><strong>Turn the patcher off before playing ${esc(modes)}.</strong> Your active mods use containers that break there (Settings: game modes I play).<details><summary>Details</summary><ul>${items}</ul></details></div></div>`);
  }
  if (state.state_error) {
    banners.push(`<div class="banner banner-error"><span>${esc(state.state_error)}</span></div>`);
  }
  // What was dismissed is said again when it happens again.
  if (jobRunning) for (const text of dismissed) if (text !== state.patch_notice) dismissed.delete(text);
  const messages = [];
  const problems = [...localProblems, ...(state.job?.problems || [])].filter(p => !dismissed.has(p.text));
  if (problems.length) {
    const items = problems.map(p => `<p>${esc(p.text)}</p>${detailsHtml(p.details)}`).join('');
    messages.push(`<div class="banner banner-error" role="alert"><div>${items}</div><button class="btn btn-ghost btn-xs" onclick="dismiss('problems')">Dismiss</button></div>`);
  }
  // Game patched since the mods were applied, and what the last job has to say besides.
  const said = [...new Set([state.patch_notice, ...(state.job?.notices || []), ...(state.job?.warnings || [])])]
    .filter(w => w && !dismissed.has(w));
  if (said.length) {
    const items = said.slice(0, 4).map(w => `<p>${esc(w)}</p>`).join('');
    const more = said.length > 4 ? `<p>… and ${said.length - 4} more</p>` : '';
    messages.push(`<div class="banner banner-warn"><div>${items}${more}</div><button class="btn btn-ghost btn-xs" onclick="dismiss('notes')">Dismiss</button></div>`);
  }
  for (const [id, parts] of [['banners', banners], ['messages', messages]]) {
    const html = parts.join('');
    if (html !== (rendered[id] || '')) {
      rendered[id] = html;
      document.getElementById(id).innerHTML = html;
    }
  }

  if (checkingContainers && !jobRunning) {
    checkingContainers = false;
    if (!problems.length) toast(`Checked: ${state.catalog?.note || 'done.'}`);
  }

  // Only an import covers the page: the mods in the game are changed in the background.
  document.getElementById('busyOverlay').classList.toggle('open', localImporting);
  blockBehind();

  const filterGroup = document.getElementById('filterGroup');
  if (!filterGroup.children.length) {
    filterGroup.innerHTML = [{ key: 'all', label: 'All' }, ...categories()]
      .map(c => `<button class="filter-btn${c.key === activeFilter ? ' active' : ''}" data-cat="${esc(c.key)}">${esc(c.label)}</button>`).join('');
  }

  // Filter & counts
  const filtered = activeFilter === 'all' ? mods : mods.filter(m => m.category === activeFilter);
  document.getElementById('countText').textContent =
    `${filtered.filter(m => m.enabled).length} of ${filtered.length} enabled`;

  // Written again only when it changes: a button pressed meanwhile stays the same button.
  const content = document.getElementById('content');
  const show = (key, html) => {
    if (key === renderedGridKey) return false;
    renderedGridKey = key;
    content.innerHTML = html();
    return true;
  };
  if (mods.length === 0) {
    show('no mods', () => `
      <div class="empty">
        <h3>No mods yet</h3>
        <p>Drop <code>.fantome</code> or <code>.modpkg</code> files anywhere, or click Import mod.</p>
        <button class="btn btn-primary" style="margin-top:0.35rem" onclick="triggerImport()">Import mod</button>
      </div>`);
    return;
  }
  if (filtered.length === 0) {
    show(`none in ${activeFilter}`, () => `
      <div class="empty">
        <h3>No mods in ${esc(catLabel(activeFilter))}</h3>
        <p>Set the category of a mod in its settings (the gear on its card).</p>
      </div>`);
    return;
  }

  // The same cards as before are changed in place, which keeps the switches moving smoothly.
  const gridKey = JSON.stringify(filtered.map(m => [m.id, !!m.has_thumb, m.name, m.category]));
  if (!show(gridKey, () => `<div class="grid">${filtered.map(renderCard).join('')}</div>`)) {
    for (const m of filtered) {
      const card = content.querySelector(`.card[data-mod-id="${CSS.escape(m.id)}"]`);
      if (!card) continue;
      card.classList.toggle('enabled', !!m.enabled);
      const sw = card.querySelector('.switch');
      if (sw) sw.setAttribute('aria-checked', m.enabled ? 'true' : 'false');
      const dot = card.querySelector('.live-dot');
      if (dot) dot.style.display = m.applied ? '' : 'none';
      // Rebuilt only when its content changes (keeps an open popover open).
      const slot = card.querySelector('.card-warn-slot');
      const badge = cardBadge(m);
      if (slot && slot.badge !== badge) {
        slot.badge = badge;
        slot.innerHTML = badge;
      }
    }
  }
}

// Files an applied mod was installed without (not referenced by any BIN and unable to stay in
// their stock slot, or paths this patch does not have).
function skipCount(m) {
  return m.applied && Array.isArray(m.skipped) ? m.skipped.length : 0;
}
// `<wad>:<path or hash>: <reason>` -> the file name, or '' for a bare hash.
function shortFileLabel(entry) {
  const label = String(entry).split(': ')[0];
  const base = label.split('/').pop().split(':').pop().trim();
  return /^[0-9a-f]{16}$/i.test(base) ? '' : base;
}
function skipNotice(m) {
  const n = skipCount(m);
  if (!n) return '';
  const names = [...new Set(m.skipped.map(shortFileLabel).filter(Boolean))];
  const shown = names.slice(0, 3);
  const rest = n - shown.length;
  const list = shown.length ? ` (${shown.join(', ')}${rest > 0 ? ` +${rest} more` : ''})` : '';
  return `Installed without ${n} file${n === 1 ? '' : 's'}${list}: the game keeps the original for ${n === 1 ? 'it' : 'them'}.`;
}
const detailsHtml = (details) => details
  ? `<details class="details"><summary>Details</summary><p>${esc(details)}</p></details>` : '';
// The badge of a card: why the mod can't be installed, or what may look different in the game.
function cardBadge(m) {
  const lines = m.refused ? [m.refused.text] : (m.warnings || []);
  if (!lines.length) return '';
  const label = m.refused ? "Can't install" : String(lines.length);
  const text = m.refused
    ? esc(m.refused.text)
    : `<div class="card-warn-head">${WARN_SVG}<span>Applied with notes</span></div><ul>${lines.map(w => `<li>${esc(w)}</li>`).join('')}</ul>`;
  return `<span class="card-warn-wrap"><button type="button" class="card-warn${m.refused ? ' refused' : ''}" aria-label="${m.refused ? label : `${label} note${lines.length === 1 ? '' : 's'}`}: ${esc(m.name)}">${WARN_SVG}<span>${label}</span></button><div class="card-warn-pop" role="tooltip">${text}</div></span>`;
}
// Everything there is to say about a mod, for its settings.
function modNotes(m) {
  const refused = m.refused ? `<li class="refused">${esc(m.refused.text)}${detailsHtml(m.refused.details)}</li>` : '';
  return refused + [...(m.warnings || []), skipNotice(m), ...(m.notes || [])].filter(Boolean).map(w => `<li>${esc(w)}</li>`).join('');
}

function renderCard(m) {
  const subParts = [];
  if (m.champion) subParts.push(m.champion[0].toUpperCase() + m.champion.slice(1));
  if (m.author) subParts.push('by ' + m.author);
  else subParts.push(fmtMb(m.file_size));

  const preview = m.has_thumb
    ? `<img src="/api/thumb/${encodeURIComponent(m.id)}" alt="" draggable="false" />`
    : `<div class="card-placeholder"><div class="glyph">${esc((m.champion || m.name || '?').slice(0, 2))}</div><div style="font-size:0.72rem">${esc(fmtMb(m.file_size))}</div></div>`;

  return `
    <div class="card ${m.enabled ? 'enabled' : ''}" data-mod-id="${esc(m.id)}">
      <div class="card-preview">
        ${preview}
        <span class="card-badge">${esc(catLabel(m.category))}</span>
        <button class="card-del" title="Remove mod" aria-label="Remove mod" onclick="askDelete('${esc(m.id)}')">${TRASH_SVG}</button>
      </div>
      <div class="card-footer">
        <div class="card-meta">
          <div class="card-title" title="${esc(m.name)}">${esc(m.name)}</div>
          <div class="card-sub">
            <span class="live-dot" title="Currently active in League" style="${m.applied ? '' : 'display:none'}"></span>
            <span class="card-warn-slot">${cardBadge(m)}</span>
            <span class="card-sub-text" title="${esc(subParts.join(' · '))}">${esc(subParts.join(' · '))}</span>
          </div>
        </div>
        <button class="btn btn-ghost btn-icon card-gear" title="Mod settings" aria-label="Settings of ${esc(m.name)}" onclick="openModSettings('${esc(m.id)}')">${GEAR_SVG}</button>
        <button class="switch" role="switch" aria-checked="${m.enabled ? 'true' : 'false'}" aria-label="Toggle ${esc(m.name)}" onclick="toggleMod('${esc(m.id)}')">
          <span class="switch-thumb"></span>
        </button>
      </div>
    </div>`;
}

window.dismiss = (which) => {
  const job = state?.job || {};
  const texts = which === 'problems'
    ? [...localProblems, ...(job.problems || [])].map(p => p.text)
    : [state?.patch_notice, ...(job.notices || []), ...(job.warnings || [])];
  texts.filter(Boolean).forEach(t => dismissed.add(t));
  if (which === 'problems') localProblems = [];
  render();
};

// Ask for the category of the mods just imported, and what to do with other versions of them
// (`added`: { id, earlier }).
const findMod = (id) => state?.mods?.find(m => m.id === id);
function askCategories(added) {
  const rows = added.filter(a => findMod(a.id));
  if (!rows.length) return;
  document.getElementById('categoryTitle').textContent = rows.length > 1 ? 'Choose the categories' : 'Choose a category';
  document.getElementById('newMods').innerHTML = rows.map(({ id, earlier }) => {
    const m = findMod(id);
    const other = findMod(earlier) ? `<div class="new-mod earlier"><span>Your library has another version of it.</span><button class="btn btn-outline btn-xs" onclick="replaceEarlier('${esc(earlier)}', '${esc(id)}', this)">Replace it</button></div>` : '';
    return `<div class="new-mod"><span title="${esc(m.name)}">${esc(m.name)}</span><select class="input" data-id="${esc(id)}" aria-label="Category of ${esc(m.name)}" onchange="setCategory(this)">${categoryOptions(m.category)}</select></div>${other}`;
  }).join('');
  openDialog('categoryOverlay');
}
window.setCategory = async (select) => {
  const id = select.dataset.id;
  await act('/api/mod', { id, category: select.value }, 'categoryError');
  select.value = findMod(id)?.category || 'misc';
};
window.replaceEarlier = async (old, id, button) => {
  button.disabled = true;
  const done = await act('/api/replace', { old, new: id }, 'categoryError');
  button.disabled = false;
  if (!done) return;
  button.closest('.new-mod').innerHTML = '<span>Replaced the other version.</span>';
  const select = document.querySelector(`#newMods select[data-id="${CSS.escape(id)}"]`);
  select.value = findMod(id)?.category || select.value;
};

// Settings of one mod: name, category and the stock skin a skin mod replaces.
let editTarget = null;
window.openModSettings = (id) => {
  const m = findMod(id);
  if (!m) return;
  editTarget = m;
  document.getElementById('modName').value = m.name;
  document.getElementById('modCategory').innerHTML = categoryOptions(m.category);
  const skins = m.shipped_skins || [];
  document.getElementById('modSkinField').style.display = m.champion ? '' : 'none';
  document.getElementById('modSkin').value = Number(m.skin_id) || 0;
  document.getElementById('modSkinHint').textContent = '0 is the default skin.'
    + (skins.length > 1 ? ` This mod has ${skins.slice(0, 8).join(', ')}${skins.length > 8 ? ', …' : ''}.` : '');
  const notes = modNotes(m);
  document.getElementById('modNotes').innerHTML = notes;
  document.getElementById('modNotesField').style.display = notes ? '' : 'none';
  openDialog('modOverlay', document.getElementById('modName'));
};
document.getElementById('modForm').onsubmit = async (e) => {
  e.preventDefault();
  const body = { id: editTarget.id, name: document.getElementById('modName').value, category: document.getElementById('modCategory').value };
  if (editTarget.champion) body.skin_id = Number(document.getElementById('modSkin').value);
  if (await act('/api/mod', body, 'modError')) closeDialog();
};

window.toggleMod = async (id) => {
  const m = findMod(id);
  if (!m) return;
  const enabled = !m.enabled;
  const seq = ++toggleSeq;
  pendingToggles.set(id, { enabled, seq });
  m.enabled = enabled;
  render();
  await act('/api/toggle', { id, enabled });
  if (pendingToggles.get(id)?.seq === seq) pendingToggles.delete(id);
  refresh();
};

async function importPaths(paths) {
  if (localImporting || !paths?.length) return;
  localImporting = true;
  localProblems = [];
  render();
  let imported = { new: [], already: [], problems: [] };
  try {
    imported = (await ask('/api/import-paths', { paths })).imported;
  } catch (e) {
    imported.problems.push({ text: e.message, details: '' });
  }
  localImporting = false;
  localProblems = imported.problems;
  render();
  const n = imported.already.length;
  if (n === 1) toast(`"${imported.already[0]}" is already in your library.`);
  if (n > 1) toast(`${n} of these mods are already in your library.`);
  askCategories(imported.new);
}

window.triggerImport = async () => {
  if (localPicking || localImporting) return;
  localPicking = true;
  try {
    const { paths } = await api('POST', '/api/pick-mods');
    importPaths(paths);
  } catch (e) {
    fail(e.message);
  } finally {
    localPicking = false;
  }
};

window.askDelete = (id) => {
  deleteTarget = findMod(id);
  if (!deleteTarget) return;
  document.getElementById('delModName').textContent = deleteTarget.name;
  openDialog('deleteOverlay');
};
document.getElementById('delConfirm').onclick = () => {
  closeDialog();
  act('/api/delete', { id: deleteTarget.id });
};

// Buttons
document.getElementById('importBtn').onclick = window.triggerImport;
document.getElementById('reloadBtn').onclick = refresh;
document.getElementById('folderBtn').onclick = () => api('POST', '/api/open-folder').catch(() => {});
document.getElementById('disableAllBtn').onclick = () => act('/api/disable-all');
document.getElementById('patcherBtn').onclick = () => {
  if (state) act(state.patcher_active ? '/api/patcher/stop' : '/api/patcher/start');
};

// Category filters
document.getElementById('filterGroup').onclick = (e) => {
  const btn = e.target.closest('.filter-btn');
  if (!btn) return;
  activeFilter = btn.dataset.cat;
  document.querySelectorAll('.filter-btn').forEach(b => b.classList.toggle('active', b === btn));
  render();
};

// Settings dialog
function openSettings() {
  if (!state) return;
  document.getElementById('gameDirInput').value = state.settings.game_dir || '';
  document.getElementById('localeInput').value = state.settings.locale || '';
  document.getElementById('catalogNote').textContent = state.catalog?.note || '';
  document.getElementById('catalogTip').title = ['Older game files that give large mods the room they need. Checked again after each patch.', state.catalog?.details].filter(Boolean).join('\n');
  const modes = state.settings.modes || [];
  document.getElementById('modesList').innerHTML = modes.length
    ? modes.map(m => `<label><input type="checkbox" data-mode="${esc(m.key)}" ${m.played ? 'checked' : ''}/> ${esc(m.label)}</label>`).join('')
    : '<span class="hint">The install could not be read.</span>';
  document.getElementById('reduceTextures').checked = !!state.settings.allow_reduced_textures;
  document.getElementById('catalogRefresh').disabled = !!state.job?.running;
  openDialog('settingsOverlay');
}
document.getElementById('settingsBtn').onclick = openSettings;
document.getElementById('browseGameDir').onclick = async () => {
  try {
    const { dir } = await api('POST', '/api/browse-game-dir');
    if (dir) document.getElementById('gameDirInput').value = dir;
  } catch (e) {
    document.getElementById('settingsError').textContent = e.message;
  }
};
// Re-check the container catalog against the install (progress shows in the patcher button).
document.getElementById('catalogRefresh').onclick = async () => {
  if (!await act('/api/catalog/refresh', { deep: document.getElementById('catalogDeep').checked }, 'settingsError')) return;
  closeDialog();
  checkingContainers = true;
  render();
};
document.getElementById('settingsSave').onclick = async (e) => {
  const button = e.currentTarget;
  const game_dir = document.getElementById('gameDirInput').value.trim();
  const locale = document.getElementById('localeInput').value.trim();
  const body = { game_dir, locale, allow_reduced_textures: document.getElementById('reduceTextures').checked };
  const boxes = [...document.querySelectorAll('#modesList input[data-mode]')];
  if (boxes.length) body.played_modes = boxes.filter(b => b.checked).map(b => b.dataset.mode);
  button.disabled = true;
  if (await act('/api/settings', body, 'settingsError')) closeDialog();
  button.disabled = false;
};

// Files dragged over the window and dropped on it: the window says so, with their paths.
window.magnolia.dragging = (active) => {
  document.getElementById('dragOverlay').classList.toggle('open', active && !localImporting);
};
window.magnolia.dropped = (paths) => {
  document.getElementById('dragOverlay').classList.remove('open');
  importPaths(paths);
};

// League may have started or ended meanwhile.
window.addEventListener('focus', refresh);
refresh();
