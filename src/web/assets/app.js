// Gumshoe web UI. Plain JavaScript, no build step, no third-party code.
//
// Privacy rules this file follows (auditors: grep for "PRIVACY"):
//   * Never writes queries or answers to localStorage/sessionStorage/cookies.
//     The only thing kept in localStorage is the Light/Dark/Auto choice.
//   * In incognito, never puts the query in the URL (no browser history entry,
//     no reverse-proxy access-log line), and hides "Save answer".
//   * All result links open with rel="noopener noreferrer".
//   * HTML from the network is never inserted raw: text goes through
//     textContent, and the Markdown renderer escapes before formatting.
'use strict';

const REDACTED = '__gumshoe_redacted__';
// Path prefix the app is served under: '' normally, '/gumshoe' for the static
// GitHub Pages demo (set via <html data-base>). Used for in-app URLs only.
const BASE = (document.documentElement.dataset.base || '').replace(/\/$/, '');
const $ = (id) => document.getElementById(id);

/** Application state (in memory only — PRIVACY). */
const S = {
  meta: null,
  incognito: false,
  controller: null, // AbortController of the running search
  current: { query: '', mode: 'results', answer: '', sources: [], reasoning: '' },
  settings: null,
  lastFocus: null,
  status: null,          // last /api/status (drives the AI pill)
  settingsLevel: 'simple', // Settings shows 'simple' or 'advanced' (in memory only)
};

// ── Small helpers ──────────────────────────────────────────────────────────

/** Build a DOM element. `attrs` values are set as properties/attributes;
 *  children may be strings (inserted as text) or nodes. */
function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') node.className = v;
    else if (k === 'text') node.textContent = v;
    else if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else if (k in node && typeof v !== 'string') node[k] = v;
    else node.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined || c === false) continue;
    node.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return node;
}

/** JSON API call. Mutating requests carry the CSRF header. Throws Error with
 *  the server's message on failure. */
async function api(path, { method = 'GET', body } = {}) {
  const headers = { Accept: 'application/json' };
  if (method !== 'GET') headers['X-Gumshoe'] = '1';
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const resp = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  if (resp.status === 401) {
    location.href = `${BASE}/login`;
    throw new Error('Not signed in');
  }
  if (resp.status === 204) return null;
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) throw new Error(data.error || `HTTP ${resp.status}`);
  return data;
}

let toastTimer;
function toast(msg) {
  const t = $('toast');
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (t.hidden = true), 3500);
}

function hostOf(url) {
  try { return new URL(url).host.replace(/^www\./, ''); } catch { return url; }
}

function safeHref(url) {
  try {
    const u = new URL(url);
    return u.protocol === 'http:' || u.protocol === 'https:' ? u.href : null;
  } catch { return null; }
}

function when(unix) {
  const d = new Date(unix * 1000);
  return d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

// ── Markdown (small, safe subset) ──────────────────────────────────────────

function escapeHtml(s) {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
}

/** Inline formatting on already-escaped text. Citations like [2] or [1, 3]
 *  become links to the source list when that source exists. */
function inline(escaped, nSources) {
  // Protect code spans from further formatting.
  const codes = [];
  let s = escaped.replace(/`([^`]+)`/g, (_, c) => { codes.push(c); return `\u0000${codes.length - 1}\u0000`; });
  s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, (_, text, url) =>
    `<a href="${url}" target="_blank" rel="noopener noreferrer">${text}</a>`);
  s = s.replace(/\[(\d{1,2}(?:\s*,\s*\d{1,2})*)\](?!\()/g, (m, list) => {
    const nums = list.split(',').map((n) => parseInt(n, 10));
    if (!nSources || nums.some((n) => n < 1 || n > nSources)) return m;
    return nums.map((n) => `<a class="cite" href="#src-${n}" title="Source ${n}">${n}</a>`).join('');
  });
  s = s.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  s = s.replace(/(^|[^*\w])\*([^*\s][^*]*)\*(?!\*)/g, '$1<em>$2</em>');
  s = s.replace(/(^|\W)_([^_\s][^_]*)_(?=\W|$)/g, '$1<em>$2</em>');
  return s.replace(/\u0000(\d+)\u0000/g, (_, i) => `<code>${codes[+i]}</code>`);
}

/** Render Markdown to HTML. Everything is escaped first, so model output can
 *  never inject markup. Supports headings, lists, code fences, paragraphs. */
function markdown(src, nSources = 0) {
  const lines = escapeHtml(src).split('\n');
  const out = [];
  let para = [];
  let list = null; // 'ul' | 'ol'
  let fence = null;
  const flushPara = () => { if (para.length) { out.push(`<p>${inline(para.join(' '), nSources)}</p>`); para = []; } };
  const closeList = () => { if (list) { out.push(`</${list}>`); list = null; } };
  for (const raw of lines) {
    if (fence !== null) {
      if (/^\s*```/.test(raw)) { out.push(`<pre><code>${fence.join('\n')}</code></pre>`); fence = null; }
      else fence.push(raw);
      continue;
    }
    if (/^\s*```/.test(raw)) { flushPara(); closeList(); fence = []; continue; }
    const h = raw.match(/^(#{1,6})\s+(.*)$/);
    if (h) { flushPara(); closeList(); const tag = h[1].length <= 2 ? 'h2' : 'h3'; out.push(`<${tag}>${inline(h[2], nSources)}</${tag}>`); continue; }
    const ul = raw.match(/^\s*[-*+]\s+(.*)$/);
    const ol = raw.match(/^\s*\d+[.)]\s+(.*)$/);
    if (ul || ol) {
      flushPara();
      const want = ul ? 'ul' : 'ol';
      if (list !== want) { closeList(); out.push(`<${want}>`); list = want; }
      out.push(`<li>${inline((ul || ol)[1], nSources)}</li>`);
      continue;
    }
    if (!raw.trim()) { flushPara(); closeList(); continue; }
    if (list && /^\s{2,}\S/.test(raw)) { // continuation of a list item
      out[out.length - 1] = out[out.length - 1].replace(/<\/li>$/, ` ${inline(raw.trim(), nSources)}</li>`);
      continue;
    }
    closeList();
    para.push(raw.trim());
  }
  if (fence !== null) out.push(`<pre><code>${fence.join('\n')}</code></pre>`);
  flushPara();
  closeList();
  return out.join('\n');
}

// ── Mode / incognito ───────────────────────────────────────────────────────

function currentMode() {
  return document.querySelector('input[name="mode"]:checked').value;
}

function updatePickers() {
  $('mode-hint').textContent = MODE_HINTS[currentMode()] || '';
}

/** Switch lighting and defaults. PRIVACY: the URL becomes /incognito with no
 *  query, and the page is cleared so earlier results don't linger on screen. */
function setIncognito(on) {
  S.incognito = on;
  if (on) document.documentElement.dataset.mode = 'incognito';
  else delete document.documentElement.dataset.mode;
  $('incognito').checked = on;
  const m = S.meta;
  if (m) {
    // Incognito switches to the VPN by itself (Settings → Privacy).
    $('tunnel').value = on ? (m.incognito_route || 'direct') : (m.default_route || 'direct');
    describeNightRoute();
  }
  renderPill(); // incognito answers come from the throwaway Hermes
  if (m) {
    applyRole();
    if (on && currentMode() === 'research') selectMode('deep');
  }
  history.replaceState(null, '', on ? `${BASE}/incognito` : `${BASE}/`);
  goHome();
  document.title = on ? 'Gumshoe (incognito)' : 'Gumshoe';
}

/** The incognito banner says where searches are going right now. */
function describeNightRoute() {
  const r = $('tunnel').value || 'direct';
  $('night-route').textContent = r !== 'direct'
    ? `Searches go out through ${r}.`
    : S.meta.tunnels.length
      ? 'Searches go out directly, without a VPN.'
      : 'Searches go out directly: add a VPN under Settings → Tunnels to hide your address.';
}

const MODE_HINTS = {
  results: 'Results: links from all your search engines, merged.',
  quick: 'Quick answer: a short answer from the top results, with numbered citations.',
  deep: 'Deep dive: reads the top pages one by one, then writes a detailed answer.',
  agent: 'Agent: for open-ended questions. Hermes plans its own searches, reads pages and keeps going until it can answer; you see each step. Slow.',
  research: 'Research: a full report from Local Deep Research. Several rounds of searching and reading; takes a few minutes. Not available in incognito.',
};

/** Back to the big centred search box with nothing on screen. */
function goHome() {
  if (S.controller) S.controller.abort();
  resetView();
  $('content').hidden = true;
  $('rail').hidden = true;
  $('empty').hidden = false;
  $('q').value = '';
  document.body.dataset.view = 'home';
  $('q').focus();
}

// Theme: Auto (follow the OS) → Light → Dark. Display preference only.
const THEMES = ['auto', 'light', 'dark'];
function currentTheme() {
  return document.documentElement.dataset.theme || 'auto';
}
function applyTheme(t) {
  if (t === 'auto') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = t;
  try { t === 'auto' ? localStorage.removeItem('gumshoe.theme') : localStorage.setItem('gumshoe.theme', t); } catch { /* fine */ }
  $('theme-btn').textContent = t[0].toUpperCase() + t.slice(1);
  $('theme-btn').title = `Theme: ${t} (click to change)`;
}

function fillSelect(select, items, selected) {
  select.replaceChildren(...items.map(([value, label]) => el('option', { value, text: label })));
  if (selected && items.some(([v]) => v === selected)) select.value = selected;
}

/** The search page only offers a route choice, and only once a tunnel
 *  exists. Which AI answers is a setting (Settings → AI). */
function fillPickers() {
  const m = S.meta;
  fillSelect($('tunnel'), [['direct', 'Direct'], ...m.tunnels.map((t) => [t.name, `${t.name} (${t.kind})`])],
    S.incognito ? (m.incognito_route || 'direct') : m.default_route);
  describeNightRoute();
  $('route-pick').hidden = m.tunnels.length === 0;
}

// ── AI status pill ─────────────────────────────────────────────────────────
//
// Answers whether the AI is working right now. Fed by /api/status, which
// pings each Hermes (health, key, loaded model) without asking the model
// anything; Settings → Status → "Run full check" does the real round trip.

/** One Hermes probe → { state: ready|busy|down, word, why }. */
function hermesState(h) {
  if (!h) return { state: 'down', word: 'Missing', why: 'No such Hermes instance is configured.' };
  if (h.reachable && h.key_ok && h.model_loaded !== false) return { state: 'ready', word: 'Ready', why: h.detail || '' };
  if (h.reachable && h.key_ok) return { state: 'busy', word: 'Updating', why: h.detail };
  if (h.reachable) return { state: 'down', word: 'Key rejected', why: h.detail };
  return { state: 'down', word: 'Offline', why: h.detail };
}

/** Which Hermes answers searches in the current lighting, if any. */
function answeringHermes() {
  const st = S.status;
  if (!st || !st.ai || st.ai.kind !== 'hermes') return null;
  const name = S.incognito ? (st.ai.incognito_instance || st.ai.instance) : st.ai.instance;
  return st.hermes.find((h) => h.name === name) || { name, missing: true };
}

function renderPill() {
  const pill = $('ai-pill');
  const st = S.status;
  let state = 'unknown';
  let text = 'AI';
  let title = 'Checking the AI…';
  if (st && st.ai) {
    const h = answeringHermes();
    if (h) {
      const s = h.missing ? hermesState(null) : hermesState(h);
      state = s.state;
      text = s.state === 'ready' ? 'Hermes ready' : `Hermes ${s.word.toLowerCase()}`;
      const model = st.ai.model ? ` using ${st.ai.model.name} (${st.ai.model.model})` : '';
      title = `Answers come from Hermes (${h.name})${model}.${s.why ? ` ${s.why}` : ''} Click for details.`;
    } else {
      state = 'ready';
      text = `AI: ${st.ai.provider}`;
      title = `Answers come straight from ${st.ai.provider}, not Hermes. Change it in Settings → AI.`;
    }
  } else if (st) {
    state = 'down'; text = 'No AI'; title = 'No AI is set up. Open Settings → AI.';
  }
  pill.dataset.state = state;
  $('ai-pill-text').textContent = text;
  pill.title = title;
  pill.setAttribute('aria-label', title);
}

let statusTimer;
async function refreshStatus() {
  clearTimeout(statusTimer);
  try { S.status = await api('/api/status'); } catch { S.status = null; }
  renderPill();
  // Poll faster while Hermes is starting or reloading its settings.
  const h = answeringHermes();
  const settling = h && !h.missing && hermesState(h).state !== 'ready';
  statusTimer = setTimeout(refreshStatus, settling ? 5000 : 30000);
}

// ── Running a search ───────────────────────────────────────────────────────

function resetView() {
  S.current = { query: '', mode: currentMode(), answer: '', sources: [], reasoning: '' };
  $('notices').replaceChildren();
  $('answer').replaceChildren();
  $('answer-tools').hidden = true;
  $('reasoning').hidden = true;
  $('reasoning').querySelector('pre').textContent = '';
  $('results').replaceChildren();
  $('results-block').hidden = true;
  $('engine-errors').hidden = true;
  $('sources').replaceChildren();
  $('sources-box').hidden = true;
  $('steps').replaceChildren();
  $('steps-box').hidden = true;
  $('route').replaceChildren();
  $('backend').replaceChildren();
  $('backend').hidden = true;
  $('fanout').replaceChildren();
  $('fanout').hidden = true;
  setStatus('');
}

function setStatus(text, busy = false) {
  const s = $('status');
  s.textContent = text;
  s.classList.toggle('busy', busy && !!text);
}

function addNotice(text, isError = false) {
  $('notices').append(el('p', { class: isError ? 'notice error' : 'notice', text }));
}

async function runSearch(query, mode) {
  query = query.trim();
  if (!query) return;
  if (S.controller) S.controller.abort();
  S.controller = new AbortController();
  resetView();
  S.current.query = query;
  S.current.mode = mode;
  document.body.dataset.view = 'results';
  $('empty').hidden = true;
  $('content').hidden = false;
  $('rail').hidden = false;
  setStatus('Starting…', true);

  // PRIVACY: only normal mode records the query in the address bar.
  if (!S.incognito) {
    const url = `${BASE}/search?q=${encodeURIComponent(query)}`;
    if (location.pathname + location.search !== url) history.pushState({ query, mode }, '', url);
    document.title = `${query} · Gumshoe`;
  }

  const body = {
    query, mode, incognito: S.incognito,
    tunnel: $('tunnel').value || null,
    // null = the configured AI (Settings → AI); the server picks the
    // throwaway Hermes for incognito.
    provider: null,
    instance: null,
  };
  let resp;
  try {
    resp = await fetch('/api/answer', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Gumshoe': '1', Accept: 'text/event-stream' },
      body: JSON.stringify(body),
      signal: S.controller.signal,
    });
  } catch (e) {
    if (e.name !== 'AbortError') { setStatus(''); addNotice(`Could not reach Gumshoe: ${e.message}`, true); }
    return;
  }
  if (resp.status === 401) { location.href = '/login'; return; }
  if (!resp.ok) {
    const data = await resp.json().catch(() => ({}));
    setStatus('');
    addNotice(data.error || `HTTP ${resp.status}`, true);
    return;
  }
  await readEvents(resp, S.controller.signal);
}

/** Parse the SSE body: events are separated by a blank line, each with one or
 *  more `data:` lines carrying JSON. */
async function readEvents(resp, signal) {
  const reader = resp.body.getReader();
  const decoder = new TextDecoder();
  let buf = '';
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      let idx;
      while ((idx = buf.search(/\r?\n\r?\n/)) !== -1) {
        const block = buf.slice(0, idx);
        buf = buf.slice(idx).replace(/^\r?\n\r?\n/, '');
        const data = block.split(/\r?\n/).filter((l) => l.startsWith('data:')).map((l) => l.slice(5).trimStart()).join('\n');
        if (data) {
          try { handleEvent(JSON.parse(data)); } catch (e) { console.warn('bad event', e); }
        }
      }
    }
  } catch (e) {
    if (!signal.aborted) addNotice(`Connection lost: ${e.message}`, true);
  } finally {
    setStatus('');
  }
}

let renderQueued = false;
function queueAnswerRender() {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    $('answer').innerHTML = markdown(S.current.answer, S.current.sources.length);
  });
}

function handleEvent(ev) {
  switch (ev.type) {
    case 'status': setStatus(ev.message, true); break;
    case 'notice': addNotice(ev.message); break;
    case 'route':
      $('route').replaceChildren('Searching via ', el('b', { text: ev.name === 'direct' ? 'direct connection' : ev.name }),
        ev.incognito ? ', incognito' : '');
      break;
    case 'queries':
      // Query fan-out: the extra searches run next to the question.
      $('fanout').hidden = false;
      $('fanout').replaceChildren('Also searched ', ...ev.queries.flatMap((q, i) => [i ? ', ' : '', el('q', { text: q })]));
      break;
    case 'backend':
      $('backend').hidden = false;
      $('backend').replaceChildren('Answer from ', el('b', { text: ev.label }));
      break;
    case 'results': renderResults(ev.outcome); break;
    case 'sources':
      S.current.sources = ev.sources;
      renderSources(ev.sources);
      break;
    case 'source_summary': {
      const li = document.getElementById(`src-${ev.index}`);
      if (li) {
        li.querySelector('.summary')?.remove();
        const div = el('div', { class: ev.fetched ? 'summary' : 'summary snippet' });
        div.innerHTML = markdown(ev.summary); // markdown() escapes first: safe
        li.append(div);
      }
      break;
    }
    case 'step':
      $('steps-box').hidden = false;
      $('steps-title').textContent = ev.tool === 'research' ? 'Research progress' : 'Agent steps';
      $('steps').append(el('li', {}, ev.tool === 'research' ? null : el('span', { class: 'tool', text: ev.tool.replace(/^mcp__/, '').replace(/__/g, ' / ') }),
        el('span', { class: 'detail', text: ev.detail })));
      break;
    case 'reasoning': {
      S.current.reasoning += ev.text;
      const box = $('reasoning');
      box.hidden = false;
      box.querySelector('pre').textContent = S.current.reasoning;
      break;
    }
    case 'delta':
      S.current.answer += ev.text;
      queueAnswerRender();
      break;
    case 'done':
      setStatus('');
      if (S.current.answer.trim()) {
        $('answer-tools').hidden = false;
        // PRIVACY: nothing to save in incognito, nor where saving is off.
        $('save-btn').hidden = S.incognito || S.meta.history_allowed === false;
      }
      break;
    case 'error':
      setStatus('');
      addNotice(ev.message, true);
      refreshStatus(); // an AI failure usually shows up in the pill too
      break;
  }
}

function renderResults(outcome) {
  $('results-block').hidden = false;
  const n = outcome.results.length;
  $('results-meta').textContent = `${n} result${n === 1 ? '' : 's'} in ${outcome.took_ms} ms`;
  if (outcome.errors.length) {
    $('engine-errors').hidden = false;
    $('engine-errors').textContent = 'Not answering: ' + outcome.errors.map((e) => `${e.engine} (${e.message})`).join('; ');
  }
  if (!n) {
    $('results').replaceChildren(el('li', { class: 'result' }, 'No results. Try other words, or check the engines in Settings.'));
    return;
  }
  $('results').replaceChildren(...outcome.results.map((r) => {
    const href = safeHref(r.url);
    return el('li', { class: 'result' },
      href ? el('a', { class: 'title', href, target: '_blank', rel: 'noopener noreferrer', text: r.title || r.url })
        : el('span', { class: 'title', text: r.title }),
      el('div', { class: 'where' },
        el('span', { class: 'host', text: hostOf(r.url) }),
        el('span', { class: 'engines' }, ...r.engines.map((e) => el('span', { text: e })))),
      r.snippet ? el('p', { text: r.snippet }) : null);
  }));
}

function renderSources(sources) {
  $('sources-box').hidden = false;
  $('sources').replaceChildren(...sources.map((s) => {
    const href = safeHref(s.url);
    return el('li', { id: `src-${s.index}` },
      el('span', { class: 'n', text: s.index }),
      href ? el('a', { href, target: '_blank', rel: 'noopener noreferrer', text: s.title || s.url }) : el('span', { text: s.title }),
      el('span', { class: 'host', text: hostOf(s.url) }));
  }));
}

// ── Save / copy ────────────────────────────────────────────────────────────

async function saveAnswer() {
  if (S.incognito) return; // PRIVACY
  const c = S.current;
  try {
    await api('/api/saved', { method: 'POST', body: { query: c.query, mode: c.mode, answer: c.answer, sources: c.sources, incognito: false } });
    toast('Answer saved');
  } catch (e) { toast(`Could not save: ${e.message}`); }
}

async function copyAnswer() {
  const c = S.current;
  const refs = c.sources.map((s) => `[${s.index}] ${s.title} ${s.url}`).join('\n');
  try {
    await navigator.clipboard.writeText(refs ? `${c.answer}\n\n${refs}\n` : c.answer);
    toast('Copied');
  } catch { toast('Copy failed: your browser blocked clipboard access'); }
}

// ── Drawer: history, saved, settings ───────────────────────────────────────

function openDrawer(kind, tab) {
  const d = $('drawer');
  S.drawer = kind;
  S.lastFocus = document.activeElement;
  $('scrim').hidden = false;
  d.hidden = false;
  requestAnimationFrame(() => (d.dataset.open = 'true'));
  const titles = { history: 'History', saved: 'Saved answers', settings: 'Settings' };
  $('drawer-title').textContent = titles[kind];
  const body = $('drawer-body');
  body.replaceChildren(el('p', { class: 'status busy', text: 'Loading…' }));
  ({ history: renderHistory, saved: renderSaved, settings: renderSettings })[kind](body, tab).catch((e) =>
    body.replaceChildren(el('p', { class: 'notice error', text: e.message })));
  $('drawer-close').focus();
}

function closeDrawer() {
  const d = $('drawer');
  if (d.dataset.open !== 'true') return;
  d.dataset.open = 'false';
  $('scrim').hidden = true;
  setTimeout(() => (d.hidden = true), 250);
  S.lastFocus?.focus();
  // Settings lock again when you close them: back to normal use.
  if (S.drawer === 'settings' && canLock()) lockSettings();
  S.drawer = null;
}

/** Unlocked with the in-page password (not a full sign-in or no login)? */
const canLock = () => S.meta.role === 'admin' && S.meta.protect === 'settings' && S.meta.auth_mode === 'password' && !S.meta.demo;

async function lockSettings() {
  try { await api('/api/lock', { method: 'POST' }); } catch { /* the session just expires */ }
  await reloadMeta();
  applyRole();
}

/** Settings are locked: ask for the password, then show them. */
function renderUnlock(body, tab) {
  if (S.meta.auth_mode !== 'password') {
    body.replaceChildren(el('p', { class: 'form-help', text: 'Settings are locked. Sign in through your reverse proxy to change them.' }));
    return;
  }
  const pw = el('input', { type: 'password', autocomplete: 'current-password', required: true });
  const msg = el('p', { class: 'notice error', hidden: true });
  const form = el('form', { class: 'unlock', onsubmit: async (e) => {
    e.preventDefault();
    msg.hidden = true;
    try {
      await api('/api/unlock', { method: 'POST', body: { password: pw.value } });
    } catch (err) {
      msg.textContent = err.message; msg.hidden = false; pw.select();
      return;
    }
    await reloadMeta();
    applyRole();
    await renderSettings(body, tab);
  } },
    el('h3', { text: 'Settings are locked' }),
    el('p', { class: 'form-help', text: 'Enter the password to change settings. They lock again when you close this panel. Searching never needs the password.' }),
    el('label', { class: 'field stacked' }, el('span', { text: 'Password' }), pw),
    msg,
    el('div', { class: 'row' }, el('button', { class: 'btn btn-primary', type: 'submit', text: 'Unlock' })));
  body.replaceChildren(form);
  pw.focus();
}

async function renderHistory(body) {
  if (!S.meta.history_enabled) {
    body.replaceChildren(el('p', { class: 'form-help', text: 'History is turned off (Settings, Privacy). Existing entries are listed below.' }));
  } else body.replaceChildren();
  const filter = el('input', { type: 'search', placeholder: 'Filter history', class: 'filter' });
  const list = el('ul', { class: 'list' });
  const load = async () => {
    const items = await api(`/api/history?limit=200&q=${encodeURIComponent(filter.value)}`);
    list.replaceChildren(...(items.length ? items.map((h) => el('li', {},
      el('button', { class: 'link', type: 'button', text: h.query, onclick: () => { closeDrawer(); $('q').value = h.query; runSearch(h.query, currentMode()); } }),
      el('span', { class: 'when', text: `${when(h.created_at)}, ${h.mode}` }),
      el('button', { class: 'btn btn-quiet btn-danger', type: 'button', text: 'Delete', 'aria-label': `Delete ${h.query}`,
        onclick: async () => { await api(`/api/history/${h.id}`, { method: 'DELETE' }); load(); } }),
    )) : [el('li', { text: 'No searches yet.' })]));
  };
  filter.addEventListener('input', () => load());
  const clear = el('button', { class: 'btn btn-danger', type: 'button', text: 'Clear all history', onclick: async () => {
    if (!confirm('Delete every search in history? This cannot be undone.')) return;
    await api('/api/history', { method: 'DELETE' });
    toast('History cleared');
    load();
  } });
  body.append(el('div', { class: 'row' }, filter, clear), list);
  await load();
}

async function renderSaved(body) {
  const items = await api('/api/saved');
  const list = el('ul', { class: 'list' });
  const draw = (rows) => list.replaceChildren(...(rows.length ? rows.map((s) => el('li', {},
    el('button', { class: 'link', type: 'button', text: s.query, onclick: () => showSaved(s.id) }),
    el('span', { class: 'when', text: when(s.created_at) }),
    el('button', { class: 'btn btn-quiet btn-danger', type: 'button', text: 'Delete', onclick: async () => {
      await api(`/api/saved/${s.id}`, { method: 'DELETE' });
      draw(rows.filter((r) => r.id !== s.id));
    } }),
  )) : [el('li', { text: 'Nothing saved yet. Use "Save answer" under an answer.' })]));
  draw(items);
  body.replaceChildren(list);
}

async function showSaved(id) {
  const s = await api(`/api/saved/${id}`);
  closeDrawer();
  if (S.controller) S.controller.abort();
  resetView();
  S.current = { query: s.query, mode: s.mode, answer: s.answer, sources: s.sources, reasoning: '' };
  $('q').value = s.query;
  document.body.dataset.view = 'results';
  $('empty').hidden = true;
  $('content').hidden = false;
  $('rail').hidden = false;
  $('route').textContent = `Saved ${when(s.created_at)}`;
  if (s.sources.length) renderSources(s.sources);
  $('answer').innerHTML = markdown(s.answer, s.sources.length);
}

// Settings ------------------------------------------------------------------

/* Field schema: [key, label, type, extra]. Types: text, opt (text, empty →
   null), secret, number, optnum, bool, select (extra = options). */
const SCHEMAS = {
  engines: [
    ['name', 'Name', 'text'], ['kind', 'Type', 'select', ['duckduckgo', 'searxng', 'brave', 'mock']],
    ['enabled', 'Enabled', 'bool'], ['weight', 'Weight', 'number'], ['base_url', 'Base URL', 'opt'],
    ['api_key_env', 'API key env var', 'opt'], ['api_key', 'API key', 'secret'],
    ['self_routed', 'Runs on this server, and its own traffic already uses my tunnel', 'bool'],
  ],
  providers: [
    ['name', 'Name', 'text'], ['base_url', 'Base URL (with /v1)', 'text'], ['model', 'Model', 'model'],
    ['api_key_env', 'API key env var', 'opt'], ['api_key', 'API key', 'secret'],
    ['local', 'Runs on my hardware', 'bool'], ['use_egress', 'Send through search route', 'bool'],
    ['temperature', 'Temperature', 'optnum'], ['kind', 'Type', 'select', ['openai', 'hermes', 'mock']],
    ['hermes', 'Hermes instance', 'opt'],
  ],
  hermes: [
    ['name', 'Name', 'text'], ['base_url', 'Base URL (with /v1)', 'text'],
    ['api_key_env', 'API key env var', 'opt'], ['api_key', 'API key', 'secret'],
    ['ephemeral', 'Throwaway (incognito) instance', 'bool'], ['soul_mode', 'SOUL delivery', 'select', ['system', 'file', 'none']],
    ['soul_path', 'SOUL.md path (file mode)', 'opt'], ['model', 'Model override', 'opt'], ['provider', 'Provider override', 'opt'],
    ['seed_results', 'Give the agent our results first', 'bool'], ['kind', 'Type', 'select', ['hermes', 'mock']],
  ],
  search: [
    ['timeout_secs', 'Engine timeout (s)', 'number'], ['max_results', 'Max results', 'number'],
    ['region', 'Region (e.g. us-en)', 'opt'], ['safe_search', 'Safe search', 'select', [0, 1, 2]],
  ],
  ai: [
    ['quick_max_sources', 'Quick: sources', 'number'], ['deep_max_sources', 'Deep: pages read', 'number'],
    ['page_char_limit', 'Deep: characters per page', 'number'], ['summary_concurrency', 'Deep: parallel summaries', 'number'],
    ['request_timeout_secs', 'Model timeout (s)', 'number'],
    ['fan_out_queries', 'Fan-out: extra searches', 'number'],
  ],
  research: [
    ['depth', 'Report length', 'select', ['quick', 'detailed']],
    ['read_pages', 'Research reads pages itself', 'bool'],
    ['timeout_secs', 'Give up after (s)', 'number'],
  ],
  research_advanced: [
    ['enabled', 'Research mode on', 'bool'], ['base_url', 'Local Deep Research URL', 'text'],
    ['username', 'Gumshoe\'s LDR account', 'text'], ['password', 'Its password', 'secret'],
    ['password_env', 'Password env var', 'opt'], ['search_token', 'Search token', 'secret'],
    ['search_token_env', 'Search token env var', 'opt'],
  ],
  incognito: [
    ['require_tunnel', 'Refuse incognito without a tunnel', 'bool'],
    ['require_local_models', 'Only local models in incognito', 'bool'],
    ['agent_policy', 'Agent in incognito', 'select', ['ephemeral_only', 'any', 'disabled']],
  ],
};

/** One form row. `onSelect` (optional) runs after a dropdown changes, so a
 *  form can redraw when a choice changes which fields apply. */
// Model lists fetched from endpoints, per session (keyed by endpoint).
const MODEL_LISTS = new Map();

/** A model name box with the endpoint's own model list as suggestions
 *  (POST /api/models: the server asks the endpoint with the stored key, so
 *  the key never reaches the browser). Typing filters the list; any name
 *  can still be typed by hand. */
function modelPicker(p) {
  const id = `models-${Math.random().toString(36).slice(2)}`;
  const options = el('datalist', { id });
  const input = el('input', { type: 'text', list: id, value: p.model || '', placeholder: 'Model name', spellcheck: 'false', autocomplete: 'off',
    oninput: (e) => (p.model = e.target.value.trim()) });
  const note = el('small', { class: 'picker-note' });
  const load = async (fresh) => {
    if (!p.base_url || kindOf(p) === 'hermes') { note.textContent = ''; return; }
    const key = `${p.name} ${p.base_url} ${p.api_key ? 'key' : ''} ${p.api_key_env || ''}`;
    if (fresh || !MODEL_LISTS.has(key)) MODEL_LISTS.set(key, api('/api/models', { method: 'POST', body: p }));
    note.textContent = 'Loading the model list…';
    try {
      const { models } = await MODEL_LISTS.get(key);
      options.replaceChildren(...models.map((m) => el('option', { value: m })));
      note.textContent = models.length
        ? `${models.length} model${models.length === 1 ? '' : 's'} available here: type to filter, or open the list.`
        : 'This endpoint listed no models; type the name.';
    } catch (e) {
      MODEL_LISTS.delete(key);
      note.textContent = `Couldn't load the model list: ${e.message}`;
    }
  };
  load(false);
  return el('div', { class: 'model-picker' }, input, options,
    el('div', { class: 'picker-row' }, note,
      el('button', { class: 'btn btn-quiet', type: 'button', text: 'Reload list', onclick: () => load(true) })));
}

function field(obj, [key, label, type, extra], onSelect) {
  let input;
  if (type === 'model') {
    input = modelPicker(obj);
  } else if (type === 'bool') {
    input = el('input', { type: 'checkbox', checked: !!obj[key], onchange: (e) => (obj[key] = e.target.checked) });
  } else if (type === 'select') {
    input = el('select', { onchange: (e) => {
      obj[key] = typeof extra[0] === 'number' ? Number(e.target.value) : e.target.value;
      onSelect?.();
    } },
      ...extra.map((o) => el('option', { value: String(o), text: String(o) })));
    input.value = String(obj[key] ?? extra[0]);
  } else if (type === 'secret') {
    const stored = obj[key] === REDACTED;
    input = el('input', { type: 'password', autocomplete: 'off', placeholder: stored ? 'Stored. Leave blank to keep it.' : '',
      oninput: (e) => (obj[key] = e.target.value === '' ? (stored ? REDACTED : null) : e.target.value) });
  } else {
    const numeric = type === 'number' || type === 'optnum';
    input = el('input', { type: numeric ? 'number' : 'text', step: numeric ? 'any' : undefined, value: obj[key] ?? '',
      oninput: (e) => {
        const v = e.target.value;
        if (type === 'number') obj[key] = Number(v);
        else if (type === 'optnum') obj[key] = v === '' ? null : Number(v);
        else if (type === 'opt') obj[key] = v === '' ? null : v;
        else obj[key] = v;
      } });
  }
  return el('label', { class: 'field' }, el('span', { text: label }), input);
}

function objectForm(obj, schema) {
  return el('div', {}, ...schema.map((f) => field(obj, f)));
}

/** Editable list of objects. `schema` is a field list, or a function of the
 *  item returning one (fields that depend on the item's type). */
function listEditor(arr, schema, makeNew, noun) {
  const box = el('div');
  const fieldsFor = (item) => (typeof schema === 'function' ? schema(item) : schema);
  const draw = () => box.replaceChildren(
    ...arr.map((item, i) => el('fieldset', { class: 'item' },
      el('legend', { text: item.name || `New ${noun}` }),
      ...fieldsFor(item).map((f) => field(item, f, draw)),
      el('div', { class: 'row' }, el('button', { class: 'btn btn-quiet btn-danger', type: 'button', text: `Remove ${noun}`,
        onclick: () => { arr.splice(i, 1); draw(); } })))),
    el('button', { class: 'btn', type: 'button', text: `Add ${noun}`, onclick: () => { arr.push(makeNew()); draw(); } }));
  draw();
  return box;
}

async function saveSettings() {
  try {
    const res = await api('/api/settings', { method: 'PUT', body: S.settings });
    const failed = (res.soul_sync || []).filter((r) => !r.ok);
    toast(failed.length ? `Saved, but SOUL.md sync failed for ${failed.map((f) => f.instance).join(', ')}` : 'Settings saved');
    await reloadMeta();
    S.settings = await api('/api/settings');
    refreshStatus(); // a new model makes Hermes reload: show it in the pill
  } catch (e) { toast(`Not saved: ${e.message}`); }
}

const saveButton = () => el('div', { class: 'row' }, el('button', { class: 'btn btn-primary', type: 'button', text: 'Save settings', onclick: saveSettings }));

const kindOf = (p) => p.kind || 'openai';
// A Hermes-type provider has no URL, model or key of its own.
const providerFields = (p) => SCHEMAS.providers.filter(([k]) =>
  (kindOf(p) === 'hermes' ? ['name', 'kind', 'hermes'] : SCHEMAS.providers.map(([n]) => n).filter((n) => n !== 'hermes')).includes(k));
const metaProvider = (name) => (S.meta.providers || []).find((p) => p.name === name) || {};

/** "Who writes answers" + "Model Hermes uses": the main AI choice. */
function aiChoices() {
  const cfg = S.settings;
  const endpoints = cfg.providers.filter((p) => kindOf(p) === 'openai');
  const hermesProviders = cfg.providers.filter((p) => kindOf(p) === 'hermes');
  const managed = cfg.hermes.filter((h) => h.managed);
  const box = el('div');
  const needsKey = (name) => (metaProvider(name).needs_key ? ' (needs an API key: add it under Advanced → Models)' : '');

  const choice = (p, title, help) => el('label', { class: 'choice' },
    el('input', { type: 'radio', name: 'ai-provider', value: p.name, checked: cfg.ai.default_provider === p.name,
      onchange: () => { cfg.ai.default_provider = p.name; draw(); } }),
    el('b', { text: title }), el('small', { text: help }));

  const draw = () => {
    const cards = [
      ...hermesProviders.map((p) => {
        const inst = cfg.hermes.find((h) => h.name === p.hermes);
        const own = inst && inst.managed;
        return choice(p, own ? 'Gumshoe\'s Hermes (recommended)' : `Hermes: ${p.hermes}`,
          own ? 'Hermes reads the search results and writes the answer. Incognito searches go to a separate throwaway Hermes that keeps nothing.'
            : 'Answers come from this Hermes instance, which uses its own model.');
      }),
      ...endpoints.map((p) => choice(p, `${p.name} directly`,
        `${p.model || '(no model set)'} at ${hostOf(p.base_url)}, without Hermes.${needsKey(p.name)}`)),
    ];
    const parts = [el('h3', { text: 'Who writes answers' }), el('div', { class: 'choices', role: 'radiogroup' }, ...cards)];
    if (!hermesProviders.length) {
      parts.push(el('p', { class: 'form-help', text: 'Hermes is not set up as an answerer. Advanced → Models: add a provider with type "hermes" and the Hermes instance name.' }));
    }
    if (managed.length && endpoints.length) {
      const current = managed[0].managed.provider || endpoints[0].name;
      const modelBox = el('div');
      const showModel = (name) => {
        const p = endpoints.find((x) => x.name === name);
        modelBox.replaceChildren(p ? el('div', { class: 'field' }, el('span', { text: 'Model' }), modelPicker(p)) : '');
      };
      const sel = el('select', { onchange: (e) => {
        managed.forEach((h) => (h.managed.provider = e.target.value || null));
        showModel(e.target.value);
      } },
        ...endpoints.map((p) => el('option', { value: p.name, text: `${p.name} (${hostOf(p.base_url)})${needsKey(p.name)}` })));
      sel.value = current;
      showModel(current);
      parts.push(el('h3', { text: 'Model Hermes uses' }),
        el('label', { class: 'field' }, el('span', { text: 'Provider' }), sel),
        modelBox,
        el('p', { class: 'form-help', text: 'Used by both of Gumshoe\'s Hermes containers (normal and incognito). The model list comes from the provider itself. A new choice applies after Save; Hermes restarts itself in the background to load it, which the status light at the top shows. To add a provider such as DeepInfra or OpenRouter, or an API key, use Advanced → Models.' }));
    }
    box.replaceChildren(...parts);
  };
  draw();
  return box;
}

/** Query fan-out (as in Google's AI Mode) per answer mode. */
function fanOutField() {
  const ai = S.settings.ai;
  const box = (key, label) => el('label', { class: 'field' }, el('span', { text: label }),
    el('input', { type: 'checkbox', checked: !!ai[key], onchange: (e) => (ai[key] = e.target.checked) }));
  return el('div', {},
    el('h3', { text: 'Search several angles' }),
    box('fan_out_deep', 'Deep dive'),
    box('fan_out_quick', 'Quick answer'),
    el('p', { class: 'form-help', text: 'Before searching, the AI splits your question into a few extra searches (other terms, sub-questions, recent news); all of them run at once and the results are merged. Better coverage for a few extra seconds. Quick answer is off by default to keep it quick.' }));
}

/** Research mode (Local Deep Research). */
function researchSettings() {
  const r = S.settings.research;
  const adv = S.settingsLevel === 'advanced';
  if (!r.enabled && !adv) {
    return el('div', {}, el('h3', { text: 'Research' }),
      el('p', { class: 'form-help', text: 'Research mode writes full reports with Local Deep Research. It isn\'t installed: run ./install.sh --research on the server.' }));
  }
  return el('div', {},
    el('h3', { text: 'Research' }),
    objectForm(r, SCHEMAS.research),
    adv ? objectForm(r, SCHEMAS.research_advanced) : null,
    el('p', { class: 'form-help', text: 'Local Deep Research searches through Gumshoe (your engines and route) and uses the same model as Hermes. With "reads pages itself" on, it opens the pages it reads from this server, not through your VPN; off, it works from search snippets only. Reports are kept by Local Deep Research, so Research is never available in incognito.' }));
}

function defaultModeField() {
  const sel = el('select', { onchange: (e) => (S.settings.ui.default_mode = e.target.value) },
    ...Object.keys(MODE_HINTS).map((m) => el('option', { value: m, text: MODE_HINTS[m].split(':')[0] })));
  sel.value = S.settings.ui.default_mode;
  return el('div', {},
    el('h3', { text: 'Opens in' }),
    el('label', { class: 'field' }, el('span', { text: 'Default mode' }), sel),
    el('label', { class: 'field' }, el('span', { text: 'Write the logo by hand when the page opens' }),
      el('input', { type: 'checkbox', checked: S.settings.ui.handwriting !== false, onchange: (e) => (S.settings.ui.handwriting = e.target.checked) })),
    el('p', { class: 'form-help', text: 'The mode Gumshoe opens in, on every device. Picking another mode on the search page lasts until you reload. Light or dark colours are set per browser with the button at the top right.' }));
}

/** "When I go incognito, search through": automatic VPN (first tunnel),
 *  a specific tunnel, or direct. Maps onto incognito.auto_tunnel and
 *  incognito.default_tunnel (Config::incognito_route). */
function incognitoRouteField() {
  const inc = S.settings.incognito;
  const tunnels = S.settings.tunnels.map((t) => t.name);
  const value = inc.default_tunnel ? inc.default_tunnel : inc.auto_tunnel ? '__auto__' : 'direct';
  const sel = el('select', { onchange: (e) => {
    const v = e.target.value;
    inc.default_tunnel = v === '__auto__' || v === 'direct' ? null : v;
    inc.auto_tunnel = v !== 'direct';
  } },
    el('option', { value: '__auto__', text: tunnels.length ? `My VPN, automatically (now ${tunnels[0]})` : 'My VPN, automatically (none set up yet)' }),
    ...tunnels.map((t) => el('option', { value: t, text: t })),
    el('option', { value: 'direct', text: 'No VPN: the same as normal searches' }));
  sel.value = value;
  return el('label', { class: 'field' }, el('span', { text: 'When I go incognito, search through' }), sel);
}

/** What the password protects, and what works without it. */
function accessSettings() {
  const a = S.settings.auth;
  if (a.mode === 'none') {
    return el('div', {}, el('h3', { text: 'Password' }),
      el('p', { class: 'form-help', text: 'There is no password, so anyone who can reach Gumshoe can change these settings. To lock them, rerun ./install.sh --password \'...\' on the server.' }));
  }
  const protect = el('select', { onchange: (e) => (a.protect = e.target.value) },
    el('option', { value: 'settings', text: 'Only settings (recommended)' }),
    el('option', { value: 'everything', text: 'Everything: sign in before searching' }));
  protect.value = a.protect;
  const modes = el('div', { class: 'row' }, ...Object.keys(MODE_HINTS).map((m) => el('label', {},
    el('input', { type: 'checkbox', checked: a.visitor_modes.includes(m),
      onchange: (e) => { a.visitor_modes = a.visitor_modes.filter((x) => x !== m); if (e.target.checked) a.visitor_modes.push(m); } }),
    ` ${MODE_HINTS[m].split(':')[0]}`)));
  return el('div', {},
    el('h3', { text: 'Password' }),
    el('label', { class: 'field' }, el('span', { text: 'The password protects' }), protect),
    el('label', { class: 'field' }, el('span', { text: 'Without it, people can use' }), modes),
    el('label', { class: 'field' }, el('span', { text: 'History and saved answers without it' }),
      el('input', { type: 'checkbox', checked: a.visitor_history, onchange: (e) => (a.visitor_history = e.target.checked) })),
    el('label', { class: 'field' }, el('span', { text: 'Settings stay unlocked for (minutes)' }),
      el('input', { type: 'number', min: 1, value: a.unlock_minutes, oninput: (e) => (a.unlock_minutes = Number(e.target.value)) })),
    el('p', { class: 'form-help', text: 'Normally Gumshoe opens straight to search and only Settings ask for the password: SOUL.md, Hermes, models, engines and tunnels can\'t be changed without it, and nobody can pick a different AI than yours. Settings lock again when you close the panel. Turn off "History and saved answers" if other people use your Gumshoe: their searches then aren\'t recorded and they can\'t see yours.' }));
}

/* Tabs: [name, render, levels]. Simple shows the everyday choices; Advanced
   adds every field, API keys, and the raw configuration. */
const TABS = [
  ['AI', () => el('div', {}, aiChoices(), fanOutField(), researchSettings(), defaultModeField(),
    S.settingsLevel === 'advanced' ? el('div', {}, el('h3', { text: 'Answer tuning' }), objectForm(S.settings.ai, SCHEMAS.ai)) : null,
    saveButton()), ['simple', 'advanced']],
  ['Search', () => el('div', {},
    el('p', { class: 'form-help', text: 'Every engine that is on is asked for each search, and the results are merged.' }),
    el('ul', { class: 'list' }, ...S.settings.engines.map((e) => el('li', {},
      el('label', { class: 'row' }, el('input', { type: 'checkbox', checked: !!e.enabled, onchange: (ev) => (e.enabled = ev.target.checked) }), ` ${e.name}`),
      el('span', { class: 'when', text: e.kind })))),
    el('p', { class: 'form-help', text: 'To add an engine (SearXNG, Brave with an API key) or change weights, switch to Advanced.' }),
    saveButton()), ['simple']],
  ['Engines', () => el('div', {},
    el('p', { class: 'form-help', text: 'Every enabled engine is queried for each search and the results are merged. A higher weight ranks that engine\'s results higher. SearXNG needs json enabled under search.formats. Brave needs an API key.' }),
    listEditor(S.settings.engines, SCHEMAS.engines, () => ({ name: '', kind: 'searxng', enabled: true, weight: 1, base_url: 'http://searxng:8080' }), 'engine'),
    el('h3', { text: 'Search behaviour' }), objectForm(S.settings.search, SCHEMAS.search), saveButton()), ['advanced']],
  ['Models', () => el('div', {},
    el('p', { class: 'form-help', text: 'Model endpoints (type "openai"): any OpenAI-compatible server, such as llama.cpp\'s llama-server, vLLM, Ollama (/v1) or OpenRouter. Put a cloud key in "API key" (stored in gumshoe.toml, never shown again) or name an environment variable. Hermes can use any of these; pick which under AI. A provider of type "hermes" sends answers through that Hermes instance instead.' }),
    listEditor(S.settings.providers, providerFields, () => ({ name: '', base_url: 'https://openrouter.ai/api/v1', model: '', local: false, use_egress: false, kind: 'openai' }), 'model provider'),
    saveButton()), ['advanced']],
  ['Hermes', () => {
    const def = el('select', { onchange: (e) => (S.settings.agent.default_instance = e.target.value || null) },
      el('option', { value: '', text: '(first regular instance)' }), ...S.settings.hermes.map((h) => el('option', { value: h.name, text: h.name })));
    def.value = S.settings.agent.default_instance || '';
    return el('div', {},
      el('p', { class: 'form-help', text: 'Hermes API servers. The two that came with Gumshoe are "managed": Gumshoe writes their config (model, tools) itself, edited under Raw config → managed. To use another Hermes you already run, add it here with its URL and API_SERVER_KEY, and give it Gumshoe\'s MCP endpoint (docs/HERMES.md). "SOUL delivery: system" sends SOUL.md with each request.' }),
      listEditor(S.settings.hermes, SCHEMAS.hermes, () => ({ name: '', base_url: 'http://hermes:8642/v1', kind: 'hermes', ephemeral: false, soul_mode: 'system', seed_results: true }), 'Hermes instance'),
      el('label', { class: 'field' }, el('span', { text: 'Agent mode uses' }), def),
      el('label', { class: 'field' }, el('span', { text: 'Agent timeout (s)' }),
        el('input', { type: 'number', value: S.settings.agent.timeout_secs, oninput: (e) => (S.settings.agent.timeout_secs = Number(e.target.value)) })),
      saveButton());
  }, ['advanced']],
  ['Privacy', () => {
    const routes = ['direct', ...S.settings.tunnels.map((t) => t.name)];
    const sel = (value, set, allowNone) => {
      const s = el('select', { onchange: (e) => set(e.target.value || null) },
        ...(allowNone ? [el('option', { value: '', text: '(none)' })] : []), ...routes.map((r) => el('option', { value: r, text: r })));
      s.value = value || '';
      return s;
    };
    return el('div', {},
      el('p', { class: 'form-help', text: 'Incognito never writes history or saved answers. These settings decide how strict it is.' }),
      objectForm(S.settings.incognito, SCHEMAS.incognito),
      incognitoRouteField(),
      el('label', { class: 'field' }, el('span', { text: 'Normal-mode route' }), sel(S.settings.egress.default_route, (v) => (S.settings.egress.default_route = v || 'direct'), false)),
      el('label', { class: 'field' }, el('span', { text: 'Keep search history' }),
        el('input', { type: 'checkbox', checked: S.settings.history.enabled, onchange: (e) => (S.settings.history.enabled = e.target.checked) })),
      accessSettings(),
      S.settingsLevel === 'advanced' ? el('p', { class: 'form-help', text: 'The incognito gateway (which routes the throwaway Hermes\'s own traffic) is configured in gumshoe.toml under [gateway] and needs a restart to change.' }) : null,
      saveButton());
  }, ['simple', 'advanced']],
  ['Tunnels', renderTunnels, ['simple', 'advanced']],
  ['SOUL.md', renderSoul, ['simple', 'advanced']],
  ['Status', renderStatus, ['simple', 'advanced']],
  ['Raw config', () => {
    const ta = el('textarea', { class: 'code', spellcheck: false });
    ta.value = JSON.stringify(S.settings, null, 2);
    return el('div', {},
      el('p', { class: 'form-help', text: 'The whole configuration as JSON, for fields without a form (hermes.managed, hermes.restart, gateway, mcp, auth). Stored secrets show as a placeholder and are kept unless you replace them.' }),
      ta,
      el('div', { class: 'row' }, el('button', { class: 'btn btn-primary', type: 'button', text: 'Save raw settings', onclick: async () => {
        try { S.settings = JSON.parse(ta.value); } catch (e) { toast(`Not valid JSON: ${e.message}`); return; }
        await saveSettings();
      } })));
  }, ['advanced']],
];

async function renderSettings(body, startTab) {
  if (S.meta.role === 'visitor') { renderUnlock(body, startTab); return; }
  S.settings = await api('/api/settings');
  const panel = el('div');
  const tablist = el('div', { class: 'tabs', role: 'tablist' });
  let active = startTab || 'AI';
  const show = async (name) => {
    active = name;
    tablist.querySelectorAll('button').forEach((b) => b.setAttribute('aria-selected', String(b.textContent === name)));
    panel.replaceChildren(el('p', { class: 'status busy', text: 'Loading…' }));
    const tab = TABS.find(([n]) => n === name);
    try { panel.replaceChildren(await tab[1]()); } catch (e) { panel.replaceChildren(el('p', { class: 'notice error', text: e.message })); }
  };
  const drawTabs = () => {
    const tabs = TABS.filter(([, , levels]) => levels.includes(S.settingsLevel));
    if (!tabs.some(([n]) => n === active)) active = 'AI';
    tablist.replaceChildren(...tabs.map(([name]) => el('button', { type: 'button', role: 'tab', text: name, onclick: () => show(name) })));
    show(active);
  };
  const levelBtn = (level, text) => el('button', { type: 'button', text, 'aria-pressed': String(S.settingsLevel === level),
    onclick: (e) => {
      S.settingsLevel = level;
      e.target.parentNode.querySelectorAll('button').forEach((b) => b.setAttribute('aria-pressed', String(b === e.target)));
      hint.textContent = LEVEL_HINTS[level];
      drawTabs();
    } });
  const LEVEL_HINTS = {
    simple: 'The everyday choices. API keys and every other field are under Advanced.',
    advanced: 'Every field, including API keys, model endpoints, Hermes instances and the raw configuration.',
  };
  const hint = el('p', { text: LEVEL_HINTS[S.settingsLevel] });
  const lockBtn = canLock() ? el('button', { class: 'btn btn-quiet', type: 'button', text: 'Lock', title: 'Lock settings now',
    onclick: async () => { closeDrawer(); } }) : null;
  body.replaceChildren(
    el('div', { class: 'settings-level' }, hint, lockBtn,
      el('div', { class: 'segmented', role: 'group', 'aria-label': 'Settings detail' }, levelBtn('simple', 'Simple'), levelBtn('advanced', 'Advanced'))),
    tablist, panel);
  drawTabs();
}

async function renderTunnels() {
  const box = el('div');
  const result = el('p', { class: 'form-help' });
  const testBtn = (name) => el('button', { class: 'btn', type: 'button', text: 'Test', onclick: async (e) => {
    e.target.disabled = true;
    result.textContent = `Testing ${name}…`;
    try {
      const r = await api(`/api/tunnels/${encodeURIComponent(name)}/test`, { method: 'POST' });
      result.replaceChildren(el('span', { class: 'ok', text: `${r.route}: public IP ${r.ip}` }));
    } catch (err) { result.replaceChildren(el('span', { class: 'bad', text: `${name}: ${err.message}` })); }
    e.target.disabled = false;
  } });
  const rows = [el('li', {}, el('span', { text: 'Direct (no tunnel)' }), testBtn('direct'))];
  for (const t of S.settings.tunnels) {
    rows.push(el('li', {}, el('span', { text: `${t.name} (${t.kind})` }), el('span', { class: 'row' }, testBtn(t.name),
      el('button', { class: 'btn btn-quiet btn-danger', type: 'button', text: 'Delete', onclick: async () => {
        if (!confirm(`Delete tunnel ${t.name}?`)) return;
        try { await api(`/api/tunnels/${encodeURIComponent(t.name)}`, { method: 'DELETE' }); S.settings = await api('/api/settings'); await reloadMeta(); box.replaceWith(await renderTunnels()); }
        catch (err) { toast(err.message); }
      } }))));
  }

  // WireGuard upload
  const wgName = el('input', { type: 'text', placeholder: 'e.g. mullvad-se' });
  const wgText = el('textarea', { class: 'code', placeholder: '[Interface]\nPrivateKey = …\nAddress = …\nDNS = …\n\n[Peer]\nPublicKey = …\nEndpoint = …\nAllowedIPs = 0.0.0.0/0' });
  wgText.classList.add('short');
  const wgFile = el('input', { type: 'file', accept: '.conf,text/plain', onchange: async (e) => {
    const f = e.target.files[0];
    if (!f) return;
    wgText.value = await f.text();
    if (!wgName.value) wgName.value = f.name.replace(/\.conf$/, '').replace(/[^A-Za-z0-9_-]/g, '-');
  } });
  const wgOut = el('div');
  const upload = el('button', { class: 'btn btn-primary', type: 'button', text: 'Add WireGuard tunnel', onclick: async () => {
    try {
      const r = await api('/api/tunnels/wireguard', { method: 'POST', body: { name: wgName.value.trim(), config: wgText.value } });
      wgText.value = ''; // don't keep the private key in the page
      const s = r.summary;
      wgOut.replaceChildren(el('p', { class: 'ok', text: `Added. Endpoint ${s.endpoints.join(', ')}, address ${s.address.join(', ')}, DNS ${s.dns.join(', ') || 'none'}.` }),
        s.dropped.length ? el('p', { class: 'form-help', text: `Ignored (not supported by wireproxy): ${s.dropped.join(', ')}` }) : null,
        ...s.warnings.map((w) => el('p', { class: 'notice', text: w })));
      S.settings = await api('/api/settings');
      await reloadMeta();
    } catch (err) { wgOut.replaceChildren(el('p', { class: 'notice error', text: err.message })); }
  } });

  // Plain proxy
  const pxName = el('input', { type: 'text', placeholder: 'e.g. tor' });
  const pxKind = el('select', {}, el('option', { value: 'socks5', text: 'SOCKS5' }), el('option', { value: 'http', text: 'HTTP CONNECT' }));
  const pxUrl = el('input', { type: 'text', placeholder: 'socks5://tor:9050' });
  const addProxy = el('button', { class: 'btn', type: 'button', text: 'Add proxy', onclick: async () => {
    S.settings.tunnels.push({ name: pxName.value.trim(), kind: pxKind.value, url: pxUrl.value.trim(), config_file: null });
    await saveSettings();
    box.replaceWith(await renderTunnels());
  } });

  box.append(
    el('p', { class: 'form-help', text: 'A tunnel is where searches leave from. WireGuard configs run in a userspace client (wireproxy) inside Gumshoe, with no root and nothing else on the server affected. Test shows the public IP sites see.' }),
    el('ul', { class: 'list' }, ...rows), result,
    el('h3', { text: 'Add a WireGuard config' }),
    el('label', { class: 'field' }, el('span', { text: 'Name' }), wgName),
    el('label', { class: 'field' }, el('span', { text: 'Config file' }), wgFile),
    wgText, el('div', { class: 'row' }, upload), wgOut,
    el('h3', { text: 'Add an existing proxy' }),
    el('label', { class: 'field' }, el('span', { text: 'Name' }), pxName),
    el('label', { class: 'field' }, el('span', { text: 'Type' }), pxKind),
    el('label', { class: 'field' }, el('span', { text: 'URL' }), pxUrl),
    el('div', { class: 'row' }, addProxy));
  return box;
}

async function renderSoul() {
  const data = await api('/api/soul');
  const ta = el('textarea', { class: 'code', spellcheck: true });
  ta.value = data.content;
  const out = el('div');
  const showSync = (sync) => out.replaceChildren(...(sync.length ? sync.map((r) =>
    el('p', { class: r.ok ? 'ok' : 'bad', text: `${r.instance}: ${r.message}` })) : [el('p', { class: 'form-help', text: 'No instance uses file delivery; instances with "system" delivery get the new SOUL on their next search.' })]));
  const modes = data.instances.map((i) => `${i.name} (${i.soul_mode})`).join(', ') || 'none configured';
  return el('div', {},
    el('p', { class: 'form-help', text: `SOUL.md is the persona and research rules Hermes follows in Agent mode. ${data.custom ? 'You are using a customised SOUL.' : 'You are using the SOUL bundled with Gumshoe.'} Instances: ${modes}.` }),
    ta,
    el('div', { class: 'row' },
      el('button', { class: 'btn btn-primary', type: 'button', text: 'Save SOUL.md', onclick: async () => {
        try { const r = await api('/api/soul', { method: 'PUT', body: { content: ta.value } }); toast('SOUL.md saved'); showSync(r.sync); }
        catch (e) { toast(e.message); }
      } }),
      el('button', { class: 'btn', type: 'button', text: 'Reset to bundled SOUL', onclick: async () => {
        if (!confirm('Replace your SOUL.md with the bundled one?')) return;
        const r = await api('/api/soul/reset', { method: 'POST' });
        ta.value = r.content;
        toast('SOUL.md reset');
        showSync(r.sync);
      } })),
    out);
}

async function renderStatus() {
  await refreshStatus();
  const st = S.status;
  if (!st) return el('p', { class: 'notice error', text: 'Could not read the status from Gumshoe.' });
  const box = el('div');

  // Who answers, in words.
  let who;
  if (!st.ai) who = 'No AI is set up. Choose one under AI.';
  else if (st.ai.kind === 'hermes') {
    const m = st.ai.model ? ` using ${st.ai.model.name} (${st.ai.model.model}${st.ai.model.local ? ', on your hardware' : ''})` : '';
    who = `Quick answers and Deep dives come from Hermes (${st.ai.instance})${m}. Incognito searches use ${st.ai.incognito_instance || 'the same instance'}.`;
  } else {
    who = `Quick answers and Deep dives come straight from ${st.ai.provider}${st.ai.model ? ` (${st.ai.model.model})` : ''}, not Hermes.`;
  }
  const agent = st.agent_instance ? ` Agent mode uses ${st.agent_instance}.` : '';

  const hermesRows = st.hermes.map((h) => {
    const s = hermesState(h);
    const why = s.why || (h.model ? `Model ${h.model} loaded. Key accepted.` : 'Key accepted.');
    return el('li', {}, el('span', { class: `state ${s.state}`, text: s.word }),
      el('span', { class: 'what', text: `${h.name}${h.ephemeral ? ' (incognito, throwaway)' : ''}` }),
      el('span', { class: 'why', text: why }));
  });

  // Full check: runs `gumshoe doctor` server-side.
  const checks = el('div');
  const run = el('button', { class: 'btn', type: 'button', text: 'Run full check', onclick: async () => {
    run.disabled = true;
    checks.replaceChildren(el('p', { class: 'status busy', text: 'Checking. Each Hermes runs a real search through Gumshoe, so this can take a minute…' }));
    try {
      const r = await api('/api/doctor', { method: 'POST' });
      checks.replaceChildren(el('ul', { class: 'health' }, ...r.checks.map((c) => el('li', {},
        el('span', { class: `state ${c.status}`, text: { pass: 'Pass', warn: 'Warning', fail: 'Fail' }[c.status] }),
        el('span', { class: 'what', text: c.name }),
        el('span', { class: 'why', text: c.detail })))));
    } catch (e) { checks.replaceChildren(el('p', { class: 'notice error', text: e.message })); }
    run.disabled = false;
    refreshStatus();
  } });

  const gw = st.gateway.state === 'open' ? `open, routing through ${st.gateway.route}` : st.gateway.state;
  box.append(
    el('h3', { text: 'Who answers' }),
    el('p', { class: 'form-help', text: who + agent }),
    el('h3', { text: 'Hermes' }),
    st.hermes.length ? el('ul', { class: 'health' }, ...hermesRows) : el('p', { class: 'form-help', text: 'No Hermes instance is configured.' }),
    el('div', { class: 'row' }, run, el('button', { class: 'btn btn-quiet', type: 'button', text: 'Refresh', onclick: async () => box.replaceWith(await renderStatus()) })),
    el('p', { class: 'form-help', text: 'Run full check asks the model and each Hermes to do real work (Hermes must call Gumshoe\'s search tool), the same as "gumshoe doctor" on the server.' }),
    checks,
    el('h3', { text: 'Connections' }),
    el('ul', { class: 'list' },
      el('li', {}, el('span', { text: 'Incognito gateway' }), el('span', { text: gw })),
      el('li', {}, el('span', { text: 'Running WireGuard tunnels' }), el('span', { text: st.tunnels_active.join(', ') || 'none' }))),
    el('p', { class: 'form-help', text: `Gumshoe ${S.meta.version}` }));
  return box;
}

// ── Boot ───────────────────────────────────────────────────────────────────

function selectMode(mode) {
  const r = document.querySelector(`input[name="mode"][value="${mode}"]`);
  if (r) r.checked = true;
  updatePickers();
}

async function reloadMeta() {
  S.meta = await api('/api/meta');
  fillPickers();
}

/** Match the page to what this visitor may do (auth.rs enforces it; the
 *  page just doesn't offer dead ends). Settings stay visible: they ask for
 *  the password when locked. */
function applyRole() {
  const history = S.meta.history_allowed !== false;
  $('history-btn').hidden = !history;
  $('saved-btn').hidden = !history;
  $('sign-out').action = `${BASE}/logout`;
  // A full sign-out only exists with protect = "everything".
  $('sign-out').hidden = !(S.meta.protect === 'everything' && S.meta.auth_mode === 'password' && !S.meta.demo);
  // Research needs Local Deep Research, and is never incognito (policy R6).
  const allowed = (S.meta.allowed_modes || []).filter((m) => m !== 'research' || (S.meta.research_enabled && !S.incognito));
  document.querySelectorAll('input[name="mode"]').forEach((r) => {
    r.disabled = !allowed.includes(r.value);
    r.closest('label').hidden = r.disabled;
  });
}

/** Write the cursive wordmark stroke by stroke (ui.handwriting). Purely
 *  visual: the search box has focus and takes typing the whole time. Skipped
 *  for reduced motion, after the first search, and when turned off. */
function playIntro() {
  const root = document.documentElement;
  const paths = [...document.querySelectorAll('.brand .wordmark path')];
  const wanted = S.meta?.handwriting !== false && document.body.dataset.view === 'home'
    && !matchMedia('(prefers-reduced-motion: reduce)').matches && paths.length && paths[0].animate;
  if (!wanted) { root.classList.remove('intro-pending'); return; }
  // Durations follow each stroke's real length, so the pen moves evenly.
  const lengths = paths.map((p) => p.getTotalLength());
  const total = lengths.reduce((a, b) => a + b, 0);
  const ms = 1800;
  let start = 250;
  paths.forEach((p, i) => {
    const duration = (ms * lengths[i]) / total;
    p.animate([{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }],
      { duration, delay: start, easing: 'ease-in-out', fill: 'both' });
    start += duration + 60; // the pen lifts between strokes
  });
  // The CSS class only kept the strokes hidden until the animation took over.
  requestAnimationFrame(() => root.classList.remove('intro-pending'));
}

async function init() {
  try { await reloadMeta(); } catch (e) { document.documentElement.classList.remove('intro-pending'); addNotice(e.message, true); return; }
  playIntro();
  $('demo-banner').hidden = !S.meta.demo;
  applyRole();
  const allowed = S.meta.allowed_modes || [];
  const start = allowed.includes(S.meta.default_mode) ? S.meta.default_mode : allowed[0];
  selectMode(start || 'quick'); // the configured default, every time
  applyTheme(currentTheme());
  $('theme-btn').addEventListener('click', () => applyTheme(THEMES[(THEMES.indexOf(currentTheme()) + 1) % THEMES.length]));
  const startIncognito = location.pathname.replace(/\/$/, '').endsWith('/incognito');
  const params = new URLSearchParams(location.search);
  if (startIncognito) setIncognito(true);
  updatePickers();

  document.querySelectorAll('input[name="mode"]').forEach((r) => r.addEventListener('change', () => {
    updatePickers();
    // Re-run the current query in the new mode: the common "now explain it" flow.
    if (S.current.query) runSearch(S.current.query, currentMode());
  }));
  $('search-form').addEventListener('submit', (e) => { e.preventDefault(); runSearch($('q').value, currentMode()); });
  $('incognito').addEventListener('change', (e) => setIncognito(e.target.checked));
  $('tunnel').addEventListener('change', describeNightRoute);
  $('save-btn').addEventListener('click', saveAnswer);
  $('copy-btn').addEventListener('click', copyAnswer);
  document.querySelectorAll('[data-drawer]').forEach((b) => b.addEventListener('click', () => openDrawer(b.dataset.drawer)));
  $('drawer-close').addEventListener('click', closeDrawer);
  $('ai-pill').addEventListener('click', () => openDrawer('settings', 'Status'));
  refreshStatus();
  $('scrim').addEventListener('click', closeDrawer); // click outside the panel closes it
  $('brand').addEventListener('click', (e) => { e.preventDefault(); history.replaceState(null, '', S.incognito ? `${BASE}/incognito` : `${BASE}/`); goHome(); });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && $('drawer').dataset.open === 'true') { closeDrawer(); return; }
    // Type anywhere to search: a printable key outside any form field moves
    // focus to the search box; the browser then types the key there.
    const t = e.target;
    const inField = t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName);
    if (inField || e.ctrlKey || e.metaKey || e.altKey || $('drawer').dataset.open === 'true') return;
    if (e.key === '/') { e.preventDefault(); $('q').focus(); $('q').select(); return; }
    if (e.key.length === 1 || e.key === 'Backspace') $('q').focus();
  });
  window.addEventListener('popstate', () => {
    const q = new URLSearchParams(location.search).get('q');
    if (q && !S.incognito) { $('q').value = q; runSearch(q, currentMode()); }
  });

  // Browser search-bar integration: /search?q=… (normal mode only).
  const q = params.get('q');
  if (q && !startIncognito) {
    $('q').value = q;
    runSearch(q, currentMode());
  }
}

init();
