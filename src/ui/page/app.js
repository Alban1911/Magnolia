const POWER_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/></svg>';
const SPIN_SVG = '<svg class="spin" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-6.219-8.56"/></svg>';
const SUN_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>';
const MOON_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>';
const WARN_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>';
const GEAR_SVG = document.querySelector('#settingsBtn svg').outerHTML;
const BACK_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m12 19-7-7 7-7"/><path d="M19 12H5"/></svg>';
const TRASH_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/></svg>';

let state = null;
let activeFilter = 'all';
let activeChampion = null; // the one chosen in Champion Skin ('': the mods without a champion)
let championsScroll = 0; // where the list of champions was left
let localProblems = []; // { text, details } of what this page asked for
let localImporting = false;
let localPicking = false;
let deleteTarget = null;
let checkingContainers = false; // asked for in the settings
let carouselGoes = null; // on (true) or off: what the Champ Select switch was just asked for
let artBusy = false;
let renderedGridKey = '';
const rendered = {}; // what `banners`, `messages` and `championGroup` show
const dismissed = new Set(); // texts the user dismissed
let updating = false; // the new version is being downloaded
let updateLater = ''; // the version the user does not want now
const pendingToggles = new Map(); // modId -> { enabled, always_active, seq }
let toggleSeq = 0;

// Errors of this page go into the log: a few, they may repeat.
let errorsLeft = 5;
function logError(text) {
  if (errorsLeft-- > 0) api('POST', '/api/page-error', { text: String(text) }).catch(() => {});
}
window.addEventListener('error', (e) => logError(`${e.message} (${e.filename}:${e.lineno})`));
window.addEventListener('unhandledrejection', (e) => logError(e.reason?.stack || e.reason));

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

// Theme: the page comes with the one chosen.
function showTheme(dark) {
  document.documentElement.classList.toggle('dark', dark);
  document.getElementById('themeBtn').innerHTML = dark ? SUN_SVG : MOON_SVG;
}
document.getElementById('themeBtn').onclick = () => {
  const dark = !document.documentElement.classList.contains('dark');
  showTheme(dark);
  ask('/api/look', { dark }).catch(e => fail(e.message));
};
showTheme(document.documentElement.classList.contains('dark'));

function fmtMb(bytes) {
  return (bytes / 1048576).toFixed(1) + ' MB';
}
function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}
// The champions whose name is not just their key with a capital letter.
const CHAMPION_NAMES = {
  aurelionsol: 'Aurelion Sol', belveth: "Bel'Veth", chogath: "Cho'Gath", drmundo: 'Dr. Mundo', jarvaniv: 'Jarvan IV',
  kaisa: "Kai'Sa", khazix: "Kha'Zix", kogmaw: "Kog'Maw", ksante: "K'Sante", leblanc: 'LeBlanc', leesin: 'Lee Sin',
  masteryi: 'Master Yi', missfortune: 'Miss Fortune', monkeyking: 'Wukong', nunu: 'Nunu & Willump', reksai: "Rek'Sai",
  renata: 'Renata Glasc', tahmkench: 'Tahm Kench', twistedfate: 'Twisted Fate', velkoz: "Vel'Koz", xinzhao: 'Xin Zhao',
};
const championName = (c) => (c ? CHAMPION_NAMES[c.toLowerCase()] || c[0].toUpperCase() + c.slice(1) : 'Other');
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
    if (p !== undefined) {
      m.enabled = p.enabled;
      m.always_active = p.always_active;
    }
  }
  return s;
}

function skinModeOf(m) {
  if (!m.enabled) return 'off';
  return m.always_active ? 'always' : 'carousel';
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
  renderPatcher(mods);
  renderBanners();
  renderMessages();
  // Only an import covers the page: the mods in the game are changed in the background.
  document.getElementById('busyOverlay').classList.toggle('open', localImporting);
  blockBehind();

  const filterGroup = document.getElementById('filterGroup');
  if (!filterGroup.children.length) {
    filterGroup.innerHTML = [{ key: 'all', label: 'All' }, ...categories()]
      .map(c => `<button class="filter-btn${c.key === activeFilter ? ' active' : ''}" data-cat="${esc(c.key)}">${esc(c.label)}</button>`).join('');
  }

  document.getElementById('searchBox').hidden = !mods.length;
  const words = searchWords();
  const inCategory = mods.filter(m => (activeFilter === 'all' || m.category === activeFilter) && isFound(m, words));
  // What a search finds is shown as it is, not by champion.
  const champions = activeFilter === 'skin' && !words.length ? byChampion(inCategory) : new Map();
  if (!champions.has(activeChampion)) activeChampion = null;
  renderChampionBar(champions);
  const shown = champions.get(activeChampion) || inCategory;
  const carouselOn = !!state.settings.champ_select_carousel;
  renderOffer();
  const prefix = state.patcher_active && state.settings.stop_on_close ? 'Keep Magnolia open while you play · ' : '';
  if (carouselOn && activeFilter === 'skin') {
    const selected = shown.filter(m => m.enabled).length;
    const always = shown.filter(m => m.enabled && m.always_active).length;
    const picked = shown.filter(m => m.picked && m.enabled).length;
    document.getElementById('countText').textContent =
      prefix + `${selected} of ${shown.length} in Champ Select${always ? ` · ${always} always` : ''}${picked ? ` · ${picked} picked` : ''}`;
  } else {
    const enabledCount = shown.filter(m => m.enabled).length;
    document.getElementById('countText').textContent = prefix + `${enabledCount} of ${shown.length} enabled`;
  }
  renderContent(shown, champions);
  if (dialog?.id === 'modOverlay' && editTarget) renderModArt(findMod(editTarget.id) || editTarget);
}

// Why the skins can't be offered in champion select on this PC, or ''.
function offerProblem() {
  const info = state.carousel || {};
  if (info.hook_status === 'foreign') return `another tool is registered for the League client (${info.foreign_debugger || 'unknown'}). Turn it off first.`;
  return info.dll_present ? '' : 'magnolia_client.dll is missing. Install Magnolia again.';
}

// The switch that offers the skins in champion select. What it needs from the user is a banner: `offerBanner`.
function renderOffer() {
  const on = !!state.settings.champ_select_carousel;
  const busy = carouselGoes !== null;
  const problem = on ? '' : offerProblem();
  const sw = document.getElementById('offerSwitch');
  sw.disabled = localImporting || busy || !!problem;
  sw.setAttribute('aria-checked', String(busy ? carouselGoes : on));
  sw.setAttribute('aria-busy', String(busy));
  sw.classList.toggle('waiting', on && !busy && state.carousel?.hook_status !== 'active');
  sw.title = busy ? 'Windows may ask for your permission.'
    : problem ? `Not available: ${problem}`
    : on ? 'Your skins are offered in champion select while Magnolia is open. If League is in a queue or a match, they appear after it.'
    : 'Pick your custom skins in the champion select of the League client';
}

// What champion select needs from the user, or ''.
function offerBanner() {
  const status = state.carousel?.hook_status;
  if (carouselGoes !== null || status === 'active') return '';
  const banner = (text, button) =>
    `<div class="banner banner-warn"><span>${esc(text)}</span><button class="btn btn-outline btn-xs" data-offer>${button}</button></div>`;
  if (state.settings.champ_select_carousel) {
    const problem = offerProblem();
    return problem ? banner(`Your skins are not offered in champion select: ${problem}`, 'Try again')
      : banner('Your skins are not offered in champion select yet: Windows needs your permission.', 'Ask again');
  }
  return ['leftover', 'stale'].includes(status)
    ? banner('Magnolia was not closed as usual and is still registered for the League client.', 'Clean up') : '';
}

// The button that starts and stops the patcher and tells what it does, and the one that disables all mods.
function renderPatcher(mods) {
  const totalEnabled = mods.filter(m => m.enabled).length;
  const activeCount = state.active_count || 0;
  const patcherOn = !!state.patcher_active;
  const jobRunning = !!state.job?.running;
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

  const disableAllBtn = document.getElementById('disableAllBtn');
  disableAllBtn.style.display = totalEnabled > 0 ? 'inline-flex' : 'none';
  disableAllBtn.disabled = localImporting || (patcherOn && state.league_running);
}

// Write what the element `id` shows, when it changes.
function put(id, parts) {
  const html = parts.join('');
  if (html === (rendered[id] || '')) return;
  rendered[id] = html;
  document.getElementById(id).innerHTML = html;
}

// What stays until it is no longer so.
function renderBanners() {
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
  banners.push(offerBanner());
  const update = state.update;
  if (update && update.version !== updateLater) {
    const buttons = update.can_install
      ? `<button class="btn btn-ghost btn-xs" data-release>What's new</button><button class="btn btn-primary btn-xs" data-update ${updating || state.league_running ? 'disabled' : ''} title="${state.league_running ? 'Close the match first' : 'Magnolia closes, installs it and opens again'}">${updating ? `${SPIN_SVG}Downloading…` : 'Update'}</button>`
      : '<button class="btn btn-primary btn-xs" data-release>Download page</button>';
    banners.push(`<div class="banner banner-update"><span><strong>Magnolia ${esc(update.version)}</strong> is out.</span><div>${buttons}<button class="btn btn-ghost btn-xs" data-later ${updating ? 'disabled' : ''}>Later</button></div></div>`);
  }
  put('banners', banners);
}

// What the user can dismiss: problems, and what the last job has to say.
function renderMessages() {
  const jobRunning = !!state.job?.running;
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
  put('messages', messages);
  if (checkingContainers && !jobRunning) {
    checkingContainers = false;
    if (!problems.length) toast(`Checked: ${state.catalog?.note || 'done.'}`);
  }
}

// Search: every word is somewhere in the name, the author or the champion of a mod, whatever the capitals,
// accents and punctuation ("khazix" finds Kha'Zix).
const plain = (s) => String(s ?? '').normalize('NFD').toLowerCase().replace(/[^\p{L}\p{N}\s]/gu, '');
const searchWords = () => plain(document.getElementById('searchInput').value).split(/\s+/).filter(Boolean);
function isFound(m, words) {
  if (!words.length) return true;
  const text = plain([m.name, m.author, m.champion, m.champion && championName(m.champion)].filter(Boolean).join(' '));
  return words.every(w => text.includes(w));
}

// The mods by champion, in the order of their names; those without one last.
function byChampion(mods) {
  const champions = new Map();
  const order = (a, b) => !a.champion - !b.champion || championName(a.champion).localeCompare(championName(b.champion));
  for (const m of [...mods].sort(order)) {
    const c = m.champion || '';
    if (!champions.has(c)) champions.set(c, []);
    champions.get(c).push(m);
  }
  return champions;
}

// The skins are grouped by champion: a click on a champion shows its mods. Or they are all shown, with a
// filter for each champion.
const isGrouped = (champions) => champions.size > 1;
const asList = () => !!state.settings.look?.skin_list;

function renderChampionBar(champions) {
  const layoutGroup = document.getElementById('layoutGroup');
  layoutGroup.hidden = !isGrouped(champions);
  for (const b of layoutGroup.children) {
    b.classList.toggle('active', (b.dataset.layout === 'list') === asList());
    b.setAttribute('aria-pressed', String((b.dataset.layout === 'list') === asList()));
  }
  const championGroup = document.getElementById('championGroup');
  championGroup.hidden = !isGrouped(champions) || !asList();
  const championButtons = '<button class="filter-btn">All champions</button>'
    + [...champions.keys()].map(c => `<button class="filter-btn" data-champion="${esc(c)}">${esc(championName(c))}</button>`).join('');
  put('championGroup', [championButtons]);
  for (const b of championGroup.children) b.classList.toggle('active', (b.dataset.champion ?? null) === activeChampion);
}

// The champions, or the cards of the mods `shown`.
function renderContent(shown, champions) {
  // Written again only when it changes: a button pressed meanwhile stays the same button.
  const content = document.getElementById('content');
  const show = (key, html) => {
    if (key === renderedGridKey) return false;
    renderedGridKey = key;
    content.innerHTML = html();
    return true;
  };
  if (!state.mods?.length) {
    show('no mods', () => `
      <div class="empty">
        <h3>No mods yet</h3>
        <p>Drop <code>.fantome</code> or <code>.modpkg</code> files, or folders of them, anywhere, or click Import mod.</p>
        <button class="btn btn-primary" style="margin-top:0.35rem" onclick="triggerImport()">Import mod</button>
      </div>`);
    return;
  }
  if (shown.length === 0 && searchWords().length) {
    const wanted = document.getElementById('searchInput').value.trim();
    const where = activeFilter === 'all' ? '' : ` in ${catLabel(activeFilter)}`;
    show(`none found${where}: ${wanted}`, () => `
      <div class="empty">
        <h3>No mods found${esc(where)}</h3>
        <p>Nothing matches "${esc(wanted)}".</p>
      </div>`);
    return;
  }
  if (shown.length === 0) {
    show(`none in ${activeFilter}`, () => `
      <div class="empty">
        <h3>No mods in ${esc(catLabel(activeFilter))}</h3>
        <p>Set the category of a mod in its settings (the gear on its card).</p>
      </div>`);
    return;
  }

  if (isGrouped(champions) && !asList() && activeChampion === null) {
    const tiles = [...champions].map(([c, itsMods]) => renderChampion(c, itsMods)).join('');
    show(tiles, () => `<div class="champions">${tiles}</div>`);
    return;
  }

  // The same cards as before are changed in place, which keeps the switches moving smoothly.
  const carouselOn = !!state.settings.champ_select_carousel;
  const head = asList() || activeChampion === null ? ''
    : `<div class="champion-head"><button class="btn btn-ghost btn-xs" data-back>${BACK_SVG}Back</button><h3>${esc(championName(activeChampion))}</h3></div>`;
  const gridKey = `${carouselOn}|` + head + JSON.stringify(shown.map(m => [m.id, !!m.has_thumb, m.name, m.category]));
  if (!show(gridKey, () => `${head}<div class="grid">${shown.map(renderCard).join('')}</div>`)) {
    shown.forEach(updateCard);
  }
}

// Change the card of `m` in place.
function updateCard(m) {
  const card = document.querySelector(`.card[data-mod-id="${CSS.escape(m.id)}"]`);
  if (!card) return;
  const inCarousel = !!state?.settings?.champ_select_carousel && m.category === 'skin';
  card.classList.toggle('enabled', !!m.enabled);
  const mode = card.querySelector(`.modes input[value="${skinModeOf(m)}"]`);
  if (mode) mode.checked = true;
  card.querySelector('.switch')?.setAttribute('aria-checked', m.enabled ? 'true' : 'false');
  const pillSlot = card.querySelector('.carousel-pill-slot');
  if (pillSlot) {
    const html = inCarousel ? carouselPillHtml(m) : '';
    if (pillSlot.innerHTML !== html) pillSlot.innerHTML = html;
  }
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
// The badge of a card: why the mod can't be installed, that it is outdated, or what may look different in the
// game.
function cardBadge(m) {
  const notes = m.warnings || [];
  const pill = (kind, label, name, text) => `<span class="card-warn-wrap"><button type="button" class="card-warn ${kind}" aria-label="${name}: ${esc(m.name)}">${kind === 'repaired' ? '' : WARN_SVG}<span>${label}</span></button><div class="card-warn-pop" role="tooltip">${text}</div></span>`;
  const list = notes.length ? `<div class="card-warn-head">${WARN_SVG}<span>Applied with notes</span></div><ul>${notes.map(w => `<li>${esc(w)}</li>`).join('')}</ul>` : '';
  if (m.refused) return pill('refused', "Can't install", "Can't install", esc(m.refused.text));
  const old = m.outdated ? `<p>${esc(m.outdated.text)}</p>` : '';
  if (m.outdated && !m.outdated.repaired) return pill('', 'Outdated', 'Outdated', old + list);
  if (notes.length) return pill('', String(notes.length), `${notes.length} note${notes.length === 1 ? '' : 's'}`, old + list);
  return old && pill('repaired', 'Repaired', 'Repaired', old);
}
// Everything there is to say about a mod, for its settings.
function modNotes(m) {
  const refused = m.refused ? `<li class="refused">${esc(m.refused.text)}${detailsHtml(m.refused.details)}</li>` : '';
  return refused + [m.outdated?.text, ...(m.warnings || []), skipNotice(m), ...(m.notes || [])].filter(Boolean).map(w => `<li>${esc(w)}</li>`).join('');
}

function carouselPillHtml(m) {
  if (m.picked && m.enabled) {
    return '<span class="carousel-pill picked" title="Currently picked in League\'s Champ Select">Picked</span>';
  }
  return '';
}

function renderChampion(c, itsMods) {
  const carouselOn = !!state?.settings?.champ_select_carousel;
  const on = itsMods.filter(m => m.enabled).length;
  const always = carouselOn ? itsMods.filter(m => m.enabled && m.always_active).length : 0;
  const picked = carouselOn ? itsMods.filter(m => m.picked && m.enabled).length : 0;
  const withPicture = itsMods.find(m => m.has_thumb);
  const picture = c ? `/champion/${encodeURIComponent(c)}`
    : withPicture && `/api/thumb/${encodeURIComponent(withPicture.id)}`;
  const statusText = carouselOn
    ? (on ? ` · <b>${on} in Champ Select</b>${always ? ` · <b>${always} always</b>` : ''}${picked ? ' · <b>picked</b>' : ''}` : '')
    : (on ? ` · <b>${on} on</b>` : '');
  return `
    <button class="champion ${on ? 'enabled' : ''}" data-champion="${esc(c)}">
      <span class="champion-face">${esc(championName(c).slice(0, 2))}${picture ? `<img src="${picture}" alt="" draggable="false" onerror="this.remove()" />` : ''}</span>
      <span class="champion-name">${esc(championName(c))}</span>
      <span class="champion-count">${itsMods.length} skin${itsMods.length === 1 ? '' : 's'}${statusText}</span>
    </button>`;
}

// When a skin is in the game, with Champ Select on.
function renderModes(m) {
  const id = esc(m.id);
  const mode = (key, label, tip) =>
    `<label title="${tip}"><input type="radio" name="mode-${id}" value="${key}" ${skinModeOf(m) === key ? 'checked' : ''} onchange="setSkinMode('${id}', '${key}')" />${label}</label>`;
  return `
    <div class="modes" role="radiogroup" aria-label="When to use ${esc(m.name)}">
      ${mode('off', 'Off', 'Not offered in champion select and not in the game')}
      ${mode('carousel', 'Champ Select', 'Offered in champion select, in the game only when you pick it')}
      ${mode('always', 'Always', 'In the game whether you pick it or not')}
    </div>`;
}

function renderCard(m) {
  const subParts = [];
  if (m.champion) subParts.push(championName(m.champion));
  if (m.author) subParts.push('by ' + m.author);
  else subParts.push(fmtMb(m.file_size));

  const inCarousel = !!state?.settings?.champ_select_carousel && m.category === 'skin';

  const preview = m.has_thumb
    ? `<img src="/api/thumb/${encodeURIComponent(m.id)}" alt="" draggable="false" />`
    : `<div class="card-placeholder"><div class="glyph">${esc((m.champion || m.name || '?').slice(0, 2))}</div><div style="font-size:0.72rem">${esc(fmtMb(m.file_size))}</div></div>`;

  const toggle = inCarousel ? ''
    : `<button class="switch" role="switch" aria-checked="${m.enabled ? 'true' : 'false'}" aria-label="Toggle ${esc(m.name)}" onclick="toggleMod('${esc(m.id)}')"><span class="switch-thumb"></span></button>`;

  return `
    <div class="card ${m.enabled ? 'enabled' : ''}" data-mod-id="${esc(m.id)}">
      <div class="card-preview">
        ${preview}
        <span class="card-badge">${esc(catLabel(m.category))}</span>
        <button class="card-del" title="Remove mod" aria-label="Remove mod" onclick="askDelete('${esc(m.id)}')">${TRASH_SVG}</button>
        ${inCarousel ? renderModes(m) : ''}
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
        <span class="carousel-pill-slot">${inCarousel ? carouselPillHtml(m) : ''}</span>
        <button class="btn btn-ghost btn-icon card-gear" title="Mod settings" aria-label="Settings of ${esc(m.name)}" onclick="openModSettings('${esc(m.id)}')">${GEAR_SVG}</button>
        ${toggle}
      </div>
    </div>`;
}

// A new version of Magnolia: its setup runs once the window is closed.
document.getElementById('banners').addEventListener('click', async (e) => {
  if (e.target.closest('[data-release]')) api('POST', '/api/open-release').catch(e => fail(e.message));
  // Ask again for what is on, or remove what was left.
  if (e.target.closest('[data-offer]')) offerSkins(!!state.settings.champ_select_carousel);
  if (e.target.closest('[data-later]')) {
    updateLater = state.update.version;
    render();
  }
  if (e.target.closest('[data-update]') && !updating) {
    updating = true;
    render();
    const done = await act('/api/update');
    updating = false;
    render();
    if (done) window.ipc?.postMessage('close');
  }
});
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

// Settings of one mod: name, category, and Champ Select art for skins.
let editTarget = null;
function renderModArt(m) {
  const isSkin = m && m.category === 'skin';
  const field = document.getElementById('modArtField');
  const form = document.getElementById('modForm');
  field.hidden = !isSkin;
  form.classList.toggle('modal-wide', isSkin);
  if (!isSkin) return;

  const art = m.art || {};
  const id = encodeURIComponent(m.id);
  const showSlot = (img, empty, has, scanned, url) => {
    if (has || !scanned) {
      if (img.dataset.src !== url) {
        img.dataset.src = url;
        img.onload = () => { img.hidden = false; empty.hidden = true; };
        img.onerror = () => { img.hidden = true; empty.hidden = false; };
        img.src = url;
      }
      if (has) {
        img.hidden = false;
        empty.hidden = true;
      }
    } else {
      img.hidden = true;
      img.dataset.src = '';
      img.removeAttribute('src');
      empty.hidden = false;
    }
  };
  showSlot(
    document.getElementById('modArtBgImg'),
    document.getElementById('modArtBgEmpty'),
    !!art.has_bg,
    !!art.bg_scanned,
    `/api/carousel/bg/${id}?v=${art.bg_version || 0}`,
  );
  showSlot(
    document.getElementById('modArtTileImg'),
    document.getElementById('modArtTileEmpty'),
    !!art.has_tile,
    !!art.tile_scanned,
    `/api/carousel/tile/${id}?v=${art.tile_version || 0}`,
  );

  document.getElementById('modArtBgReset').hidden = !art.custom_bg;
  document.getElementById('modArtTileReset').hidden = !art.custom_tile;
  for (const idBtn of ['modArtBgReplace', 'modArtBgReset', 'modArtTileReplace', 'modArtTileReset']) {
    document.getElementById(idBtn).disabled = artBusy;
  }
}
async function changeModArt(kind, reset) {
  if (!editTarget || artBusy) return;
  artBusy = true;
  renderModArt(findMod(editTarget.id) || editTarget);
  try {
    let body = { id: editTarget.id, kind };
    if (reset) {
      body.reset = true;
    } else {
      const { path } = await api('POST', '/api/carousel/pick-art');
      if (!path) return;
      body.path = path;
    }
    await act('/api/carousel/art', body, 'modError');
  } catch (e) {
    document.getElementById('modError').textContent = e.message;
  } finally {
    artBusy = false;
    if (editTarget) renderModArt(findMod(editTarget.id) || editTarget);
  }
}
document.getElementById('modArtBgReplace').onclick = () => changeModArt('bg', false);
document.getElementById('modArtBgReset').onclick = () => changeModArt('bg', true);
document.getElementById('modArtTileReplace').onclick = () => changeModArt('tile', false);
document.getElementById('modArtTileReset').onclick = () => changeModArt('tile', true);

window.openModSettings = (id) => {
  const m = findMod(id);
  if (!m) return;
  editTarget = m;
  document.getElementById('modName').value = m.name;
  document.getElementById('modCategory').innerHTML = categoryOptions(m.category);
  const notes = modNotes(m);
  document.getElementById('modNotes').innerHTML = notes;
  document.getElementById('modNotesField').style.display = notes ? '' : 'none';
  renderModArt(m);
  openDialog('modOverlay', document.getElementById('modName'));
};
document.getElementById('modForm').onsubmit = async (e) => {
  e.preventDefault();
  const body = { id: editTarget.id, name: document.getElementById('modName').value, category: document.getElementById('modCategory').value };
  if (await act('/api/mod', body, 'modError')) closeDialog();
};

window.toggleMod = async (id) => {
  const m = findMod(id);
  if (!m) return;
  const enabled = !m.enabled;
  const seq = ++toggleSeq;
  pendingToggles.set(id, { enabled, always_active: false, seq });
  m.enabled = enabled;
  m.always_active = false;
  render();
  await act('/api/toggle', { id, enabled });
  if (pendingToggles.get(id)?.seq === seq) pendingToggles.delete(id);
  refresh();
};

window.setSkinMode = async (id, mode) => {
  const m = findMod(id);
  if (!m) return;
  const enabled = mode !== 'off';
  const always_active = mode === 'always';
  const seq = ++toggleSeq;
  pendingToggles.set(id, { enabled, always_active, seq });
  m.enabled = enabled;
  m.always_active = always_active;
  render();
  await act('/api/toggle', { id, mode });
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
document.getElementById('discordBtn').onclick = () => api('POST', '/api/open-discord').catch(() => {});
document.getElementById('folderBtn').onclick = () => api('POST', '/api/open-folder').catch(() => {});
document.getElementById('disableAllBtn').onclick = () => act('/api/disable-all');
document.getElementById('patcherBtn').onclick = () => {
  if (state) act(state.patcher_active ? '/api/patcher/stop' : '/api/patcher/start');
};

// Search. Escape empties it, as in any search field.
document.getElementById('searchInput').oninput = render;
window.addEventListener('keydown', (e) => {
  if (!e.ctrlKey || e.altKey || e.shiftKey || e.key.toLowerCase() !== 'f') return;
  e.preventDefault();
  if (!dialog) document.getElementById('searchInput').select();
});

// Category filters
document.getElementById('filterGroup').onclick = (e) => {
  const btn = e.target.closest('.filter-btn');
  if (!btn) return;
  activeFilter = btn.dataset.cat;
  activeChampion = null;
  document.querySelectorAll('#filterGroup .filter-btn').forEach(b => b.classList.toggle('active', b === btn));
  render();
};
document.getElementById('championGroup').onclick = (e) => {
  const btn = e.target.closest('.filter-btn');
  if (!btn) return;
  activeChampion = btn.dataset.champion ?? null;
  render();
};
document.getElementById('layoutGroup').onclick = (e) => {
  const btn = e.target.closest('.filter-btn');
  if (!btn) return;
  const skin_list = btn.dataset.layout === 'list';
  state.settings.look.skin_list = skin_list;
  activeChampion = null;
  render();
  ask('/api/look', { skin_list }).catch(e => fail(e.message));
};
// Open a champion, or go back to all of them.
document.getElementById('content').onclick = (e) => {
  const tile = e.target.closest('[data-champion]');
  if (!tile && !e.target.closest('[data-back]')) return;
  const page = document.querySelector('.page');
  if (tile) championsScroll = page.scrollTop;
  activeChampion = tile ? tile.dataset.champion : null;
  render();
  page.scrollTop = tile ? 0 : championsScroll;
};

async function offerSkins(on) {
  if (!state || carouselGoes !== null) return;
  carouselGoes = on;
  render();
  await act('/api/carousel/toggle', { enabled: on });
  carouselGoes = null;
  render();
}
document.getElementById('offerSwitch').onclick = () => offerSkins(!state?.settings.champ_select_carousel);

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
  document.getElementById('stopOnClose').checked = !!state.settings.stop_on_close;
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
document.getElementById('openLog').onclick = () => api('POST', '/api/open-log').catch(() => {});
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
  const body = {
    game_dir,
    locale,
    allow_reduced_textures: document.getElementById('reduceTextures').checked,
    stop_on_close: document.getElementById('stopOnClose').checked,
  };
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
