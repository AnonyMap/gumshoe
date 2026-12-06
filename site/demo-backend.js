// Static demo backend for the GitHub Pages build.
//
// GitHub Pages only serves files, so this script stands in for Gumshoe's
// server: it intercepts the UI's fetch('/api/...') calls and answers them in
// the browser, mirroring `gumshoe serve --demo` (src/search/mock.rs and
// src/llm/mock.rs). Nothing leaves the page: there are no real searches,
// models or agents here.
//
// The settings, meta and SOUL.md snapshots come from assets/demo-data.js,
// which scripts/build-pages.sh captures from a real `gumshoe serve --demo`,
// so the Settings page always matches the current code.
'use strict';
(() => {
  const DATA = window.GUMSHOE_DEMO;
  // Who "answers" in the demo, as the real demo server labels it.
  const BACKEND = 'Hermes (demo-hermes, demo)';
  const settings = structuredClone(DATA.settings);
  let soul = DATA.soul.content;
  const history = [];
  const saved = [];
  let nextId = 1;
  const now = () => Math.floor(Date.now() / 1000);
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  // ── Fake engine (port of src/search/mock.rs) ────────────────────────────
  const HOST = 'gumshoe-demo.example';
  const TEMPLATES = [
    ['A practical guide to {q}', 'fieldnotes', 'Step-by-step walkthrough of {q}, with the trade-offs people usually discover too late.'],
    ['{q}: frequently asked questions', 'answers', 'Short answers to the most common questions about {q}, kept up to date by volunteers.'],
    ['Benchmarks: how {q} performs in practice', 'benchlab', 'We measured {q} on three workloads; results vary more with configuration than hardware.'],
    ['Is {q} worth it? A community discussion', 'forum', 'Long-time users weigh in on {q}: most like it, a vocal minority prefers simpler tools.'],
    ['The history of {q}', 'chronicle', 'How {q} came to be, which ideas it borrowed, and what changed along the way.'],
    ['Common mistakes with {q} and how to avoid them', 'pitfalls', 'Five mistakes newcomers make with {q}; the second one causes most support requests.'],
    ['Official documentation for {q}', 'docs', 'Reference documentation for {q}: installation, configuration and troubleshooting.'],
    ['{q} vs the alternatives', 'compare', 'Side-by-side comparison of {q} with two popular alternatives, including costs.'],
  ];
  function search(q) {
    const slug = q.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
    const results = TEMPLATES.map(([t, site, s], i) => ({
      title: t.replaceAll('{q}', q), url: `https://${site}.${HOST}/${slug}`,
      snippet: s.replaceAll('{q}', q), engines: ['demo-web'], score: 1 / (61 + i),
    }));
    return { results, errors: [], took_ms: 1 };
  }
  function pageSummary(r, q) {
    const site = new URL(r.url).host.split('.')[0];
    return [
      `- ${r.snippet}`,
      `- This demo page from the "${site}" site explains that ${q} is best understood by starting small, measuring results, and only then adding complexity.`,
      `- It also notes that opinions on ${q} differ: practitioners value reliability, while newcomers mostly care about how quickly they can get started.`,
    ].join('\n');
  }

  // ── Fake model (port of src/llm/mock.rs) ───────────────────────────────
  const FOOTER = '\n\n_Static demo on GitHub Pages: answers come from a built-in fake model. Install Gumshoe to use your own engines and models._';
  function answer(mode, q, titles) {
    const c = (i) => (titles[i] ? `[${i + 1}]` : '');
    if (mode === 'quick') {
      return `**${q}** comes down to configuration and use case more than anything else ${c(0)}${c(2)}.\n\n` +
        `- *${titles[0]}* walks through the practical steps ${c(0)}.\n` +
        `- Measured results vary with setup rather than hardware ${c(2)}.\n` +
        `- Community opinion is mostly positive, with some preferring simpler tools ${c(3)}.${FOOTER}`;
    }
    if (mode === 'deep') {
      return `## TL;DR\nFor **${q}**, the sources agree you should start small, measure, and only then add complexity ${c(0)}${c(1)}.\n\n` +
        `## Details\n- **Getting started:** ${titles[0]} recommends a step-by-step approach ${c(0)}.\n` +
        `- **Expectations:** reliability matters most to practitioners; newcomers care about setup speed ${c(1)}${c(2)}.\n` +
        `- **Pitfalls:** most problems come from configuration mistakes rather than the tool itself ${c(2)}.\n\n` +
        `## Where sources disagree\nOne source is more cautious about the trade-offs than the others ${c(1)}.${FOOTER}`;
    }
    return `**Summary:** after searching and reading the top pages, the evidence on **${q}** points to a measured, incremental approach.\n\n` +
      `The [practical guide](https://fieldnotes.${HOST}/) and the [FAQ](https://answers.${HOST}/) agree on the basics; ` +
      `the benchmark write-up adds that configuration matters more than hardware.${FOOTER}`;
  }

  // ── Streaming answers (mirrors src/ai/mod.rs::run) ─────────────────────
  function sse(produce, signal) {
    const enc = new TextEncoder();
    let cancelled = false;
    const stream = new ReadableStream({
      async start(ctrl) {
        const send = (ev) => {
          if (cancelled || signal?.aborted) throw new Error('aborted');
          ctrl.enqueue(enc.encode(`data: ${JSON.stringify(ev)}\n\n`));
        };
        try { await produce(send); ctrl.close(); } catch { try { ctrl.close(); } catch { /* closed */ } }
      },
      cancel() { cancelled = true; },
    });
    return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
  }

  async function streamText(send, text) {
    for (const word of text.split(/(?<= )/)) {
      send({ type: 'delta', text: word });
      await sleep(14);
    }
  }

  function runAnswer(req, signal) {
    const q = (req.query || '').trim();
    if (!q) return json({ error: 'Type something to search for.' }, 400);
    const mode = req.mode;
    if (!req.incognito && settings.history.enabled) {
      history.unshift({ id: nextId++, query: q, mode, created_at: now() });
    }
    return sse(async (send) => {
      if (mode !== 'results') send({ type: 'status', message: 'Connecting…' });
      send({ type: 'route', name: req.tunnel || 'direct', incognito: !!req.incognito });
      if (mode === 'research') {
        // As the demo server does it: a simulated Local Deep Research run.
        send({ type: 'backend', label: 'Local Deep Research (demo)' });
        for (const [pct, step] of [[10, 'Generating questions to research'], [35, 'Searching through Gumshoe: 3 queries'],
          [60, 'Reading and summarising 6 sources'], [85, 'Writing the report']]) {
          await sleep(350);
          send({ type: 'step', tool: 'research', detail: step });
          send({ type: 'status', message: `Researching ${pct}%… (this takes a few minutes)` });
        }
        await streamText(send, `# ${q}\n\n## Summary\n\nA research report on **${q}**, written by Local Deep Research after several rounds of searching and reading. In a real install this takes a few minutes and cites every claim.\n\n## Findings\n\n- Each round asks new sub-questions based on what the previous round found.\n- Searches go through Gumshoe, so they use your engines and your route.\n\n_Demo output: install Local Deep Research with \`./install.sh --research\` for real reports._\n`);
        send({ type: 'done' });
        return;
      }
      if (mode === 'quick' || mode === 'deep') send({ type: 'backend', label: BACKEND });
      if (mode === 'deep') {
        // Query fan-out, as the real server does it with the mock model.
        send({ type: 'status', message: 'Planning searches…' });
        await sleep(250);
        send({ type: 'queries', queries: [`${q} explained`, `${q} pros and cons`, `latest ${q}`] });
      }
      send({ type: 'status', message: 'Searching…' });
      await sleep(250);
      const outcome = search(q);
      send({ type: 'results', outcome });
      const top = (n) => outcome.results.slice(0, n);
      const refs = (rs) => rs.map((r, i) => ({ index: i + 1, title: r.title, url: r.url }));
      if (mode === 'quick') {
        const rs = top(8);
        send({ type: 'sources', sources: refs(rs) });
        send({ type: 'status', message: `Asking ${BACKEND}…` });
        await sleep(300);
        await streamText(send, answer('quick', q, rs.map((r) => r.title)));
      } else if (mode === 'deep') {
        const rs = top(5);
        send({ type: 'sources', sources: refs(rs) });
        send({ type: 'status', message: `Reading ${rs.length} pages…` });
        await sleep(500);
        send({ type: 'status', message: `Summarising with ${BACKEND}…` });
        for (let i = 0; i < rs.length; i++) {
          await sleep(300);
          send({ type: 'source_summary', index: i + 1, summary: pageSummary(rs[i], q), fetched: true });
        }
        send({ type: 'status', message: 'Writing the answer…' });
        await streamText(send, answer('deep', q, rs.map((r) => r.title)));
      } else if (mode === 'agent') {
        send({ type: 'backend', label: BACKEND });
        send({ type: 'status', message: 'Hermes (demo-hermes) is researching…' });
        send({ type: 'reasoning', text: `I'll search for "${q}", open the most relevant pages, then summarise.` });
        await sleep(350);
        send({ type: 'step', tool: 'mcp__gumshoe__web_search', detail: q });
        for (const r of top(3)) {
          await sleep(350);
          send({ type: 'step', tool: 'mcp__gumshoe__fetch_page', detail: r.url });
        }
        await streamText(send, answer('agent', q, []));
      }
      send({ type: 'done' });
    }, signal);
  }

  // ── Routing ────────────────────────────────────────────────────────────
  function json(obj, status = 200) {
    return new Response(status === 204 ? null : JSON.stringify(obj), {
      status, headers: { 'content-type': 'application/json' },
    });
  }
  function meta() {
    return {
      ...DATA.meta,
      default_mode: settings.ui.default_mode,
      history_enabled: settings.history.enabled,
      default_provider: settings.ai.default_provider,
      default_instance: settings.agent.default_instance,
      incognito: settings.incognito,
    };
  }
  const notHere = () => json({ error: 'Not available in the static demo: install Gumshoe to use tunnels.' }, 501);

  async function handle(path, method, body, url, signal) {
    const id = Number(path.split('/').pop());
    switch (true) {
      case path === '/api/meta': return json(meta());
      case path === '/api/answer' && method === 'POST': return runAnswer(body, signal);
      case path === '/api/search' && method === 'POST': return json({ route: 'direct', notices: [], outcome: search(body.query || '') });
      case path === '/api/history' && method === 'GET': {
        const f = (url.searchParams.get('q') || '').toLowerCase();
        return json(history.filter((h) => h.query.toLowerCase().includes(f)));
      }
      case path === '/api/history' && method === 'DELETE': history.length = 0; return json(null, 204);
      case path.startsWith('/api/history/') && method === 'DELETE': {
        const i = history.findIndex((h) => h.id === id);
        if (i < 0) return json({ error: 'no such entry' }, 404);
        history.splice(i, 1); return json(null, 204);
      }
      case path === '/api/saved' && method === 'GET': return json(saved.map(({ id: i, query, mode, created_at }) => ({ id: i, query, mode, created_at })));
      case path === '/api/saved' && method === 'POST': {
        if (body.incognito) return json({ error: 'incognito answers cannot be saved' }, 403);
        const item = { id: nextId++, query: body.query, mode: body.mode, answer: body.answer, sources: body.sources || [], created_at: now() };
        saved.unshift(item); return json({ id: item.id }, 201);
      }
      case path.startsWith('/api/saved/') && method === 'GET': {
        const s = saved.find((x) => x.id === id);
        return s ? json(s) : json({ error: 'no such answer' }, 404);
      }
      case path.startsWith('/api/saved/') && method === 'DELETE': {
        const i = saved.findIndex((x) => x.id === id);
        if (i < 0) return json({ error: 'no such answer' }, 404);
        saved.splice(i, 1); return json(null, 204);
      }
      case path === '/api/settings' && method === 'GET': return json(settings);
      case path === '/api/settings' && method === 'PUT': Object.assign(settings, body); return json({ ok: true, soul_sync: [] });
      case path === '/api/soul' && method === 'GET': return json({ ...DATA.soul, content: soul, custom: soul !== DATA.soul.bundled });
      case path === '/api/soul' && method === 'PUT': soul = body.content; return json({ ok: true, sync: [] });
      case path === '/api/soul/reset': soul = DATA.soul.bundled; return json({ ok: true, content: soul, sync: [] });
      case path === '/api/status': return json(DATA.status);
      // The real server asks the endpoint for its models; the preview has none.
      case path === '/api/models' && method === 'POST': return json({ models: [body.model || 'demo-model'] });
      case path === '/api/doctor' && method === 'POST': return json({ checks: [
        { status: 'pass', name: 'data directory', detail: 'nothing is stored: this preview keeps everything in your browser tab' },
        { status: 'pass', name: 'engine demo-web', detail: '8 results' },
        { status: 'warn', name: 'model', detail: 'demo Hermes: canned answers' },
        { status: 'warn', name: 'hermes', detail: 'a real install checks each Hermes container here by having it run a search through Gumshoe' },
      ] });
      case path.startsWith('/api/tunnels'): return notHere();
      default: return json({ error: `not found: ${path}` }, 404);
    }
  }

  const realFetch = window.fetch.bind(window);
  window.fetch = async (input, init = {}) => {
    const url = new URL(typeof input === 'string' ? input : input.url, location.href);
    const at = url.pathname.indexOf('/api/');
    if (url.origin !== location.origin || at < 0) return realFetch(input, init);
    const path = url.pathname.slice(at);
    const method = (init.method || 'GET').toUpperCase();
    let body = {};
    try { body = init.body ? JSON.parse(init.body) : {}; } catch { /* not JSON */ }
    return handle(path, method, body, url, init.signal);
  };
})();
