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
    location.href = '/login';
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
  const mode = currentMode();
  $('provider-pick').hidden = !(mode === 'quick' || mode === 'deep');
  $('instance-pick').hidden = mode !== 'agent';
  $('mode-hint').textContent = MODE_HINTS[mode] || '';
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
    $('tunnel').value = on ? (m.incognito.default_tunnel || 'direct') : (m.default_route || 'direct');
    if (on && m.incognito.agent_policy === 'ephemeral_only') {
      const eph = m.hermes.find((h) => h.ephemeral);
      if (eph) $('instance').value = eph.name;
    } else if (!on && m.default_instance) {
      $('instance').value = m.default_instance;
    }
  }
  history.replaceState(null, '', on ? `${BASE}/incognito` : `${BASE}/`);
  goHome();
  document.title = on ? 'Gumshoe (incognito)' : 'Gumshoe';
}

const MODE_HINTS = {
  results: 'Results: links from all your search engines, merged.',
  quick: 'Quick answer: a short answer from the top results, with numbered citations.',
  deep: 'Deep dive: reads the top pages one by one, then writes a detailed answer.',
  agent: 'Agent: hands the question to Hermes to research on its own.',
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

function fillPickers() {
  const m = S.meta;
  fillSelect($('provider'), m.providers.map((p) => [p.name, p.local ? `${p.name} (local)` : p.name]), m.default_provider);
  fillSelect($('instance'), m.hermes.map((h) => [h.name, h.ephemeral ? `${h.name} (throwaway)` : h.name]), m.default_instance);
  fillSelect($('tunnel'), [['direct', 'Direct'], ...m.tunnels.map((t) => [t.name, `${t.name} (${t.kind})`])],
    S.incognito ? (m.incognito.default_tunnel || 'direct') : m.default_route);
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
    provider: (mode === 'quick' || mode === 'deep') ? $('provider').value || null : null,
    instance: mode === 'agent' ? $('instance').value || null : null,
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
      $('steps').append(el('li', {}, el('span', { class: 'tool', text: ev.tool.replace(/^mcp__/, '').replace(/__/g, ' / ') }),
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
        $('save-btn').hidden = S.incognito; // PRIVACY: nothing to save in incognito
      }
      break;
    case 'error':
      setStatus('');
      addNotice(ev.message, true);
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

function openDrawer(kind) {
  const d = $('drawer');
  S.lastFocus = document.activeElement;
  $('scrim').hidden = false;
  d.hidden = false;
  requestAnimationFrame(() => (d.dataset.open = 'true'));
  const titles = { history: 'History', saved: 'Saved answers', settings: 'Settings' };
  $('drawer-title').textContent = titles[kind];
  const body = $('drawer-body');
  body.replaceChildren(el('p', { class: 'status busy', text: 'Loading…' }));
  ({ history: renderHistory, saved: renderSaved, settings: renderSettings })[kind](body).catch((e) =>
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
    ['name', 'Name', 'text'], ['base_url', 'Base URL (with /v1)', 'text'], ['model', 'Model', 'text'],
    ['api_key_env', 'API key env var', 'opt'], ['api_key', 'API key', 'secret'],
    ['local', 'Runs on my hardware', 'bool'], ['use_egress', 'Send through search route', 'bool'],
    ['temperature', 'Temperature', 'optnum'], ['kind', 'Type', 'select', ['openai', 'mock']],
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
  ],
  incognito: [
    ['require_tunnel', 'Refuse incognito without a tunnel', 'bool'],
    ['require_local_models', 'Only local models in incognito', 'bool'],
    ['agent_policy', 'Agent in incognito', 'select', ['ephemeral_only', 'any', 'disabled']],
  ],
};

function field(obj, [key, label, type, extra]) {
  let input;
  if (type === 'bool') {
    input = el('input', { type: 'checkbox', checked: !!obj[key], onchange: (e) => (obj[key] = e.target.checked) });
  } else if (type === 'select') {
    input = el('select', { onchange: (e) => (obj[key] = typeof extra[0] === 'number' ? Number(e.target.value) : e.target.value) },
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

function listEditor(arr, schema, makeNew, noun) {
  const box = el('div');
  const draw = () => box.replaceChildren(
    ...arr.map((item, i) => el('fieldset', { class: 'item' },
      el('legend', { text: item.name || `New ${noun}` }),
      ...schema.map((f) => field(item, f)),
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
  } catch (e) { toast(`Not saved: ${e.message}`); }
}

const saveButton = () => el('div', { class: 'row' }, el('button', { class: 'btn btn-primary', type: 'button', text: 'Save settings', onclick: saveSettings }));

const TABS = {
  General: () => {
    const sel = el('select', { onchange: (e) => (S.settings.ui.default_mode = e.target.value) },
      ...Object.keys(MODE_HINTS).map((m) => el('option', { value: m, text: MODE_HINTS[m].split(':')[0] })));
    sel.value = S.settings.ui.default_mode;
    return el('div', {},
      el('p', { class: 'form-help', text: 'The mode Gumshoe opens in, on every device. Changing the mode on the search page only lasts until you reload.' }),
      el('label', { class: 'field' }, el('span', { text: 'Default mode' }), sel),
      el('p', { class: 'form-help', text: 'Light, dark or automatic colours are set per browser with the theme button at the top right.' }),
      saveButton());
  },
  Engines: () => el('div', {},
    el('p', { class: 'form-help', text: 'Every enabled engine is queried for each search and the results are merged. A higher weight ranks that engine\'s results higher. SearXNG needs json enabled under search.formats.' }),
    listEditor(S.settings.engines, SCHEMAS.engines, () => ({ name: '', kind: 'searxng', enabled: true, weight: 1, base_url: 'http://searxng:8080' }), 'engine'),
    el('h3', { text: 'Search behaviour' }), objectForm(S.settings.search, SCHEMAS.search), saveButton()),
  Models: () => {
    const def = el('select', { onchange: (e) => (S.settings.ai.default_provider = e.target.value || null) },
      el('option', { value: '', text: '(first in list)' }), ...S.settings.providers.map((p) => el('option', { value: p.name, text: p.name })));
    def.value = S.settings.ai.default_provider || '';
    return el('div', {},
      el('p', { class: 'form-help', text: 'Any OpenAI-compatible endpoint works: llama.cpp\'s llama-server, vLLM, Ollama (/v1), OpenRouter. Mark a provider as running on your hardware to allow it in local-only incognito.' }),
      listEditor(S.settings.providers, SCHEMAS.providers, () => ({ name: '', base_url: 'http://host.containers.internal:8081/v1', model: '', local: true, use_egress: false, kind: 'openai' }), 'model provider'),
      el('label', { class: 'field' }, el('span', { text: 'Default model' }), def),
      objectForm(S.settings.ai, SCHEMAS.ai), saveButton());
  },
  Hermes: () => {
    const def = el('select', { onchange: (e) => (S.settings.agent.default_instance = e.target.value || null) },
      el('option', { value: '', text: '(first regular instance)' }), ...S.settings.hermes.map((h) => el('option', { value: h.name, text: h.name })));
    def.value = S.settings.agent.default_instance || '';
    return el('div', {},
      el('p', { class: 'form-help', text: 'Hermes API servers for Agent mode. "SOUL delivery: file" writes SOUL.md into an instance Gumshoe manages; "system" sends it with each request (works with any Hermes). Mark the incognito instance as throwaway. Wipe-after-use is set under Advanced (hermes.restart).' }),
      listEditor(S.settings.hermes, SCHEMAS.hermes, () => ({ name: '', base_url: 'http://hermes:8642/v1', kind: 'hermes', ephemeral: false, soul_mode: 'system', seed_results: true }), 'Hermes instance'),
      el('label', { class: 'field' }, el('span', { text: 'Default instance' }), def),
      el('label', { class: 'field' }, el('span', { text: 'Agent timeout (s)' }),
        el('input', { type: 'number', value: S.settings.agent.timeout_secs, oninput: (e) => (S.settings.agent.timeout_secs = Number(e.target.value)) })),
      saveButton());
  },
  Tunnels: renderTunnels,
  Privacy: () => {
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
      el('label', { class: 'field' }, el('span', { text: 'Incognito default route' }), sel(S.settings.incognito.default_tunnel, (v) => (S.settings.incognito.default_tunnel = v), true)),
      el('label', { class: 'field' }, el('span', { text: 'Normal-mode route' }), sel(S.settings.egress.default_route, (v) => (S.settings.egress.default_route = v || 'direct'), false)),
      el('label', { class: 'field' }, el('span', { text: 'Keep search history' }),
        el('input', { type: 'checkbox', checked: S.settings.history.enabled, onchange: (e) => (S.settings.history.enabled = e.target.checked) })),
      el('p', { class: 'form-help', text: 'The incognito gateway (which routes the throwaway Hermes\'s own traffic) is configured in gumshoe.toml under [gateway] and needs a restart to change.' }),
      saveButton());
  },
  'SOUL.md': renderSoul,
  Status: renderStatus,
  Advanced: () => {
    const ta = el('textarea', { class: 'code', spellcheck: false });
    ta.value = JSON.stringify(S.settings, null, 2);
    return el('div', {},
      el('p', { class: 'form-help', text: 'The whole configuration as JSON, for fields without a form (hermes.restart, gateway, mcp, auth). Stored secrets show as a placeholder and are kept unless you replace them.' }),
      ta,
      el('div', { class: 'row' }, el('button', { class: 'btn btn-primary', type: 'button', text: 'Save raw settings', onclick: async () => {
        try { S.settings = JSON.parse(ta.value); } catch (e) { toast(`Not valid JSON: ${e.message}`); return; }
        await saveSettings();
      } })));
  },
};

async function renderSettings(body) {
  S.settings = await api('/api/settings');
  const panel = el('div');
  const buttons = Object.keys(TABS).map((name) => el('button', { type: 'button', role: 'tab', text: name, onclick: () => show(name) }));
  const show = async (name) => {
    buttons.forEach((b) => b.setAttribute('aria-selected', String(b.textContent === name)));
    panel.replaceChildren(el('p', { class: 'status busy', text: 'Loading…' }));
    try { panel.replaceChildren(await TABS[name]()); } catch (e) { panel.replaceChildren(el('p', { class: 'notice error', text: e.message })); }
  };
  body.replaceChildren(el('div', { class: 'tabs', role: 'tablist' }, ...buttons), panel);
  show('General');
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
  const st = await api('/api/status');
  const gw = st.gateway.state === 'open' ? `open, routing through ${st.gateway.route}` : st.gateway.state;
  return el('div', {},
    el('ul', { class: 'list' },
      el('li', {}, el('span', { text: 'Incognito gateway' }), el('span', { text: gw })),
      el('li', {}, el('span', { text: 'Running WireGuard tunnels' }), el('span', { text: st.tunnels_active.join(', ') || 'none' })),
      ...st.hermes.map((h) => el('li', {}, el('span', { text: `Hermes: ${h.name}` }),
        el('span', { class: h.healthy ? 'ok' : 'bad', text: h.healthy ? 'healthy' : `unreachable${h.detail ? ` (${h.detail})` : ''}` })))),
    el('p', { class: 'form-help', text: `Gumshoe ${S.meta.version}` }));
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

async function init() {
  try { await reloadMeta(); } catch (e) { addNotice(e.message, true); return; }
  $('demo-banner').hidden = !S.meta.demo;
  selectMode(S.meta.default_mode || 'quick'); // the configured default, every time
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
  $('save-btn').addEventListener('click', saveAnswer);
  $('copy-btn').addEventListener('click', copyAnswer);
  document.querySelectorAll('[data-drawer]').forEach((b) => b.addEventListener('click', () => openDrawer(b.dataset.drawer)));
  $('drawer-close').addEventListener('click', closeDrawer);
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
