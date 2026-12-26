'use strict';
const $ = (s, r = document) => r.querySelector(s), $$ = (s, r = document) => [...r.querySelectorAll(s)];
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const main = $('#main');
let me, seq = 0, timer;

async function api(path, method = 'GET', body) {
  const o = { method, headers: { 'X-Requested-With': 'rl' } };
  if (body instanceof FormData) o.body = body;
  else if (body !== undefined) { o.headers['Content-Type'] = 'application/json'; o.body = JSON.stringify(body); }
  const r = await fetch('/api' + path, o);
  if (r.status === 401) { location.href = '/login' + location.hash; throw Error('Signed out'); }
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw Error(j.error || `Request failed (${r.status})`);
  return j;
}
function toast(m) { $('#toast').innerHTML = `<div>${esc(m)}</div>`; clearTimeout(toast.t); toast.t = setTimeout(() => $('#toast').innerHTML = '', 4500); }
/** Run an action from a button: block double clicks and show any error. */
async function act(btn, f) { if (btn) btn.disabled = true; try { return await f(); } catch (e) { toast(e.message); } finally { if (btn) btn.disabled = false; } }
const size = n => n > 1e9 ? (n / 1e9).toFixed(1) + ' GB' : n > 1e6 ? (n / 1e6).toFixed(1) + ' MB' : n ? Math.max(1, Math.round(n / 1e3)) + ' kB' : '';
const when = t => new Date(t * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
const langs = new Intl.DisplayNames(undefined, { type: 'language', fallback: 'code' });
const lang = c => { try { return langs.of(c); } catch { return c; } };
const https = u => /^https:\/\//.test(u || '') ? u : '';
const val = (n, v) => `value="${esc(v)}" name="${n}"`;

const routes = [
  [/^\/?$/, library, 'Library', '#/'],
  [/^\/book\/(\d+)$/, detail],
  [/^\/edit\/(\d+)$/, editBook],
  [/^\/browse(?:\/(\w+))?$/, browse, 'Browse', '#/browse/authors'],
  [/^\/shelves$/, shelves, 'Shelves', '#/shelves'],
  [/^\/find$/, find, 'Find books', '#/find'],
  [/^\/downloads$/, downloads, 'Downloads', '#/downloads'],
  [/^\/upload$/, upload, 'Upload', '#/upload', () => me.upload],
  [/^\/account$/, account, 'Account', '#/account'],
  [/^\/admin$/, admin, 'Admin', '#/admin', () => me.admin],
];
const here = () => { const [p, q] = (location.hash.slice(1) || '/').split('?'); return [p, new URLSearchParams(q)]; };
async function go() {
  clearInterval(timer);
  const n = ++seq, [p, q] = here();
  const r = routes.find(r => r[0].test(p)) || routes[0];
  $('#nav').innerHTML = routes.filter(x => x[2] && (!x[4] || x[4]())).map(x => `<a href="${x[3]}" ${x === r ? 'aria-current="page"' : ''}>${x[2]}</a>`).join('');
  try { await r[1](q, p.match(r[0])?.[1], () => n === seq); }
  catch (e) { if (n === seq) main.innerHTML = `<div class="notice bad">${esc(e.message)}</div>`; }
}

const coverHtml = b => b.has_cover
  ? `<img class="cover" loading="lazy" alt="" src="/api/books/${b.id}/cover?size=thumb&v=${encodeURIComponent(b.modified)}">`
  : `<div class="cover nocover" dir="auto">${esc(b.title)}</div>`;
const card = b => `<a class="book" href="#/book/${b.id}">${coverHtml(b)}<div class="t" dir="auto">${esc(b.title)}</div><div class="a" dir="auto">${esc(b.authors.join(', '))}</div>${b.status === 'reading' ? `<div class="meter" title="${Math.round(b.percent * 100)}% read"><i style="width:${b.percent * 100}%"></i></div>` : ''}${b.status === 'read' ? '<div class="small good">Read</div>' : ''}</a>`;

const FILTERS = ['author', 'series', 'tag', 'publisher', 'language', 'format', 'shelf'];
async function library(q, _, live) {
  const filter = FILTERS.find(k => q.get(k)), label = q.get('name');
  main.innerHTML = `<form class="bar" id="s"><input class="grow" type="search" name="q" aria-label="Search" placeholder="Search title, author, series, tag or ISBN" dir="auto" ${val('q', q.get('q') || '')}>
    <select name="sort" aria-label="Sort">${[['', 'Newest first'], ['title', 'Title'], ['author', 'Author'], ['series', 'Series'], ['pubdate', 'Publication date'], ['oldest', 'Oldest first']].map(([v, t]) => `<option value="${v}" ${q.get('sort') === v ? 'selected' : ''}>${t}</option>`).join('')}</select>
    <select name="status" aria-label="Reading status">${[['', 'Any status'], ['unread', 'Unread'], ['reading', 'Reading'], ['read', 'Read']].map(([v, t]) => `<option value="${v}" ${q.get('status') === v ? 'selected' : ''}>${t}</option>`).join('')}</select></form>
    ${filter ? `<p><b dir="auto">${esc(label || q.get(filter))}</b> · <a href="#/">Show all books</a></p>` : ''}<div id="r" class="muted">Loading…</div>`;
  const nav = (k, v) => { const [, n] = here(); v ? n.set(k, v) : n.delete(k); if (k !== 'page') n.delete('page'); location.hash = '/?' + n; };
  $('#s').onsubmit = e => { e.preventDefault(); nav('q', e.target.q.value.trim()); };
  $('#s').sort.onchange = e => nav('sort', e.target.value); $('#s').status.onchange = e => nav('status', e.target.value);
  const d = await api('/books?' + q); if (!live()) return;
  const page = +q.get('page') || 1, pages = Math.ceil(d.count / 60);
  $('#r').className = '';
  $('#r').innerHTML = d.count ? `<p class="muted small">${d.count} ${d.count === 1 ? 'book' : 'books'}</p><div class="grid">${d.results.map(card).join('')}</div>
    ${pages > 1 ? `<div class="bar" style="justify-content:center;margin-top:2rem"><button id="pv" ${page < 2 ? 'disabled' : ''}>Previous</button><span>Page ${page} of ${pages}</span><button id="nx" ${page >= pages ? 'disabled' : ''}>Next</button></div>` : ''}`
    : `<div class="notice">${q.size ? 'No books match.' : `The library is empty. ${me.upload ? '<a href="#/upload">Upload a book</a> or ' : ''}<a href="#/find">find one</a>.`}</div>`;
  if (pages > 1) { $('#pv').onclick = () => nav('page', page - 1); $('#nx').onclick = () => nav('page', page + 1); }
}

async function detail(_, id, live) {
  const [b, sh] = await Promise.all([api('/books/' + id), api('/shelves')]); if (!live()) return;
  const has = f => b.formats.some(x => x.format === f), comic = b.formats.some(f => ['cbz', 'cbr', 'cb7'].includes(f.format));
  const read = has('epub') || has('pdf') || comic;
  const targets = me.convert_to.filter(t => !has(t)), sources = b.formats.map(f => f.format).filter(f => !['cbz', 'cbr', 'cb7', 'm4b', 'mp3', 'm4a', 'kepub'].includes(f));
  const row = (k, v) => v ? `<dt>${k}</dt><dd dir="auto">${v}</dd>` : '';
  const find = v => `<a href="#/?q=${encodeURIComponent(v)}">${esc(v)}</a>`;
  main.innerHTML = `<div class="detail"><div>${b.has_cover ? `<img class="cover" alt="Cover" src="/api/books/${id}/cover?v=${encodeURIComponent(b.modified)}">` : coverHtml(b)}</div><div>
    <h1 dir="auto">${esc(b.title)}</h1><p dir="auto">${b.authors.map(find).join(', ')}</p>
    <div class="row">${me.download && read ? `<a class="btn primary" href="/read/${id}">${b.percent > 0 && b.percent < 1 ? `Continue reading (${Math.round(b.percent * 100)}%)` : 'Read'}</a>` : ''}
      ${me.edit ? `<a class="btn" href="#/edit/${id}">Edit details</a>` : ''}
      <select id="st" aria-label="Reading status">${['unread', 'reading', 'read'].map(s => `<option value="${s}" ${b.status === s ? 'selected' : ''}>${s[0].toUpperCase() + s.slice(1)}</option>`).join('')}</select>
      ${me.delete ? '<button id="del" class="danger">Move to trash</button>' : ''}</div>
    <dl>${row('Series', b.series && `${find(b.series)} #${b.series_index}`)}${row('Rating', b.rating && `${b.rating} of 5`)}${row('Tags', b.tags.map(find).join(', '))}${row('Publisher', esc(b.publisher))}${row('Published', esc(b.pubdate))}${row('Language', b.languages.map(l => esc(lang(l))).join(', '))}${Object.entries(b.identifiers).map(([k, v]) => row(esc(k.toUpperCase()), esc(v))).join('')}</dl>
    ${b.description ? `<div class="desc" dir="auto">${esc(b.description)}</div>` : ''}
    <h2>Files</h2><div class="scroll"><table><tbody>${b.formats.map(f => `<tr><td>${esc(f.format.toUpperCase())}</td><td class="num">${size(f.size)}</td><td><div class="row">${me.download ? `<a href="/api/books/${id}/file/${f.format}">Download</a>${f.format === 'epub' && !has('kepub') ? `<a href="/api/books/${id}/kepub">For Kobo</a>` : ''}<button class="link" data-send="${f.format}">Email to e-reader</button>` : ''}${me.delete && b.formats.length > 1 ? `<button class="link danger" data-rm="${f.format}">Remove</button>` : ''}</div></td></tr>`).join('')}</tbody></table></div>
    ${me.upload ? '<p><label class="btn">Add another format<input id="addf" type="file" hidden></label></p>' : ''}
    ${me.edit && me.converter && targets.length && sources.length ? `<h2>Convert</h2><form id="cv" class="row"><select name="from" aria-label="From">${sources.map(f => `<option>${f}</option>`).join('')}</select> to <select name="to" aria-label="To">${targets.map(f => `<option>${f}</option>`).join('')}</select><button>Convert</button></form>` : ''}
    <h2>Shelves</h2><div class="row">${sh.filter(s => s.mine).map(s => `<label class="row"><input type="checkbox" data-sh="${s.id}" ${b.shelves.includes(s.id) ? 'checked' : ''}>${esc(s.name)}</label>`).join('') || '<span class="muted">No shelves yet. <a href="#/shelves">Create one</a>.</span>'}</div></div></div>`;
  $('#st').onchange = e => act(null, async () => { await api(`/books/${id}/reading`, 'PUT', { status: e.target.value }); toast('Saved'); });
  $$('[data-sh]').forEach(c => c.onchange = () => act(c, () => api(`/shelves/${c.dataset.sh}/books/${id}`, c.checked ? 'PUT' : 'DELETE')));
  $$('[data-send]').forEach(x => x.onclick = () => act(x, async () => { await api(`/books/${id}/send`, 'POST', { format: x.dataset.send }); toast('Sent'); }));
  $$('[data-rm]').forEach(x => x.onclick = () => confirm(`Remove the ${x.dataset.rm.toUpperCase()} file? It goes to the trash.`) && act(x, async () => { await api(`/books/${id}/file/${x.dataset.rm}`, 'DELETE'); go(); }));
  if ($('#del')) $('#del').onclick = e => confirm(`Move “${b.title}” to the trash? An administrator can restore it for two weeks.`) && act(e.target, async () => { await api('/books/' + id, 'DELETE'); location.hash = '/'; });
  if ($('#addf')) $('#addf').onchange = e => act(null, async () => { const f = new FormData(); f.append('file', e.target.files[0]); await api(`/books/${id}/formats`, 'POST', f); go(); });
  if ($('#cv')) $('#cv').onsubmit = e => { e.preventDefault(); act($('button', e.target), async () => toast((await api(`/books/${id}/convert`, 'POST', { from: e.target.from.value, to: e.target.to.value })).message)); };
}

async function editBook(_, id, live) {
  const b = await api('/books/' + id); if (!live()) return;
  const list = s => s.split(',').map(x => x.trim()).filter(Boolean);
  const f = (l, n, v, x = '') => `<label><span>${l}</span><input dir="auto" ${val(n, v)} ${x}></label>`;
  main.innerHTML = `<div class="bar"><h1 class="grow">Edit details</h1><button id="look">Look up online</button></div><form class="fields" id="f">
    ${f('Title', 'title', b.title, 'required')}${f('Authors, separated by “&”', 'authors', b.authors.join(' & '))}
    <div class="two">${f('Series', 'series', b.series)}${f('Number in series', 'series_index', b.series_index, 'type="number" step="0.1" min="0"')}</div>
    ${f('Tags, separated by commas', 'tags', b.tags.join(', '))}
    <div class="two">${f('Publisher', 'publisher', b.publisher)}${f('Published', 'pubdate', b.pubdate, 'type="date"')}</div>
    <div class="two">${f('Languages (codes such as eng, ara)', 'languages', b.languages.join(', '))}${f('Rating, 0 to 5', 'rating', b.rating, 'type="number" step="0.5" min="0" max="5"')}</div>
    ${f('ISBN', 'isbn', b.identifiers.isbn || '')}
    <label><span>Description</span><textarea name="description" dir="auto">${esc(b.description)}</textarea></label>
    <label><span>Cover image</span><input type="file" name="cover" accept="image/*"></label><input type="hidden" name="cover_url"><div id="cv"></div>
    <div class="row"><button class="primary">Save</button><a class="btn" href="#/book/${id}">Cancel</a></div></form><dialog id="d"></dialog>`;
  const F = $('#f'), D = $('#d');
  F.onsubmit = e => { e.preventDefault(); act($('.primary', F), async () => {
    const ids = { ...b.identifiers }; F.isbn.value.trim() ? ids.isbn = F.isbn.value.trim() : delete ids.isbn;
    await api('/books/' + id, 'PATCH', { title: F.title.value, authors: F.authors.value.split('&').map(x => x.trim()).filter(Boolean), series: F.series.value, series_index: +F.series_index.value || 1, tags: list(F.tags.value), publisher: F.publisher.value, pubdate: F.pubdate.value, languages: list(F.languages.value), rating: +F.rating.value || 0, description: F.description.value, identifiers: ids, cover_url: F.cover_url.value });
    if (F.cover.files[0]) { const d = new FormData(); d.append('file', F.cover.files[0]); await api(`/books/${id}/cover`, 'POST', d); }
    location.hash = '/book/' + id; toast('Saved'); }); };
  $('#look').onclick = e => act(e.target, async () => {
    const r = await api('/discover?q=' + encodeURIComponent(F.title.value + ' ' + (F.authors.value === 'Unknown' ? '' : F.authors.value)));
    D.innerHTML = `<div class="bar"><h1 class="grow">Choose a match</h1><button id="x">Close</button></div>${r.results.map((m, i) => meta(m, `<button data-i="${i}">Use this</button>`)).join('') || '<p>Nothing found. Try a shorter title.</p>'}${r.errors.map(x => `<p class="muted small">${esc(x)}</p>`).join('')}`;
    D.showModal(); $('#x').onclick = () => D.close();
    $$('[data-i]', D).forEach(x => x.onclick = () => { const m = r.results[x.dataset.i]; const s = (n, v) => { if (v) F[n].value = v; };
      s('title', m.title); s('authors', (m.authors || []).join(' & ')); s('publisher', m.publisher); s('pubdate', m.pubdate); s('description', m.description); s('isbn', m.isbn); s('tags', (m.tags || []).join(', ')); s('languages', (m.languages || []).filter(Boolean).join(', ')); s('rating', m.rating && Math.round(m.rating * 2) / 2); s('cover_url', m.cover_url);
      $('#cv').innerHTML = https(m.cover_url) ? `<img alt="New cover" style="width:120px;border-radius:5px" src="${esc(m.cover_url)}">` : ''; D.close(); toast('Filled in. Check it, then save.'); });
  });
}
const meta = (m, action) => `<div class="item">${https(m.cover_url) ? `<img loading="lazy" alt="" referrerpolicy="no-referrer" src="${esc(m.cover_url)}">` : '<div class="ph"></div>'}<div><b dir="auto">${esc(m.title)}</b><div dir="auto">${esc((m.authors || []).join(', ') || 'Unknown author')}</div><div class="muted small">${[(m.pubdate || '').slice(0, 4), m.publisher, m.source].filter(Boolean).map(esc).join(' · ')}</div></div><div>${action}</div></div>`;

async function browse(_, kind = 'authors', live) {
  const kinds = { authors: 'author', series: 'series', tags: 'tag', publishers: 'publisher', languages: 'language', formats: 'format' };
  const v = await api('/browse/' + kind); if (!live()) return;
  const name = x => kind === 'languages' ? lang(x.name) : kind === 'formats' ? x.name.toUpperCase() : x.name;
  main.innerHTML = `<div class="bar">${Object.keys(kinds).map(k => `<a class="btn ${k === kind ? 'primary' : ''}" href="#/browse/${k}">${k[0].toUpperCase() + k.slice(1)}</a>`).join('')}</div>
    <table><tbody>${v.map(x => `<tr><td class="wide" dir="auto"><a href="#/?${kinds[kind]}=${kind === 'formats' ? x.name : x.id}&name=${encodeURIComponent(name(x))}">${esc(name(x))}</a></td><td class="num muted">${x.count} ${x.count === 1 ? 'book' : 'books'}</td></tr>`).join('') || '<tr><td class="muted">Nothing here yet.</td></tr>'}</tbody></table>`;
}

async function shelves(_, __, live) {
  const v = await api('/shelves'); if (!live()) return;
  main.innerHTML = `<h1>Shelves</h1><form id="n" class="bar" style="margin-top:1rem"><input name="name" placeholder="New shelf name" aria-label="New shelf name" dir="auto" required><label class="row"><input type="checkbox" name="pub">Visible to everyone</label><button class="primary">Create</button></form>
    <table><tbody>${v.map(s => `<tr><td class="wide" dir="auto"><a href="#/?shelf=${s.id}&name=${encodeURIComponent(s.name)}">${esc(s.name)}</a>${s.public ? ' <span class="muted small">Public</span>' : ''}</td><td class="num muted">${s.count} ${s.count === 1 ? 'book' : 'books'}</td><td>${s.mine ? `<button class="link danger" data-d="${s.id}">Delete</button>` : ''}</td></tr>`).join('') || '<tr><td class="muted">No shelves yet.</td></tr>'}</tbody></table>`;
  $('#n').onsubmit = e => { e.preventDefault(); act($('button', e.target), async () => { await api('/shelves', 'POST', { name: e.target.name.value, public: e.target.pub.checked }); go(); }); };
  $$('[data-d]').forEach(x => x.onclick = () => confirm('Delete this shelf? The books stay in the library.') && act(x, async () => { await api('/shelves/' + x.dataset.d, 'DELETE'); go(); }));
}

let last = { q: '', html: null };
const LANGS = [['ara', 'Arabic'], ['eng', 'English'], ['fra', 'French'], ['deu', 'German'], ['spa', 'Spanish'], ['ita', 'Italian'], ['por', 'Portuguese'], ['tur', 'Turkish'], ['fas', 'Persian'], ['rus', 'Russian'], ['nld', 'Dutch'], ['lat', 'Latin'], ['ell', 'Greek'], ['heb', 'Hebrew'], ['pol', 'Polish'], ['swe', 'Swedish'], ['zho', 'Chinese'], ['jpn', 'Japanese']];
const langName = c => LANGS.find(l => l[0] === c)?.[1] || c;

async function find(q) {
  const term = q.get('q') || '', details = q.get('mode') === 'details', L = q.get('lang') || '', F = q.get('format') || '', e = encodeURIComponent;
  const opt = (v, t, cur) => `<option value="${v}" ${v === cur ? 'selected' : ''}>${t}</option>`;
  main.innerHTML = `<form class="bar" id="s"><input class="grow" type="search" aria-label="Search" dir="auto" placeholder="Title or author" ${val('q', term)} required autofocus>
    ${details ? '' : `<select name="lang" aria-label="Language">${opt('', 'Any language', L)}${LANGS.map(l => opt(l[0], l[1], L)).join('')}</select><select name="format" aria-label="Format">${opt('', 'Any format', F)}${opt('epub', 'EPUB', F)}${opt('pdf', 'PDF', F)}</select>`}<button class="primary">Search</button></form>
    <p class="muted small">${details ? `Details of any book, free or not. <a href="#/find?q=${e(term)}">Search downloads instead</a>` : `Searches every source at once.${term ? ` <a href="#/find?mode=details&q=${e(term)}">Look up book details instead</a>` : ''}`}</p><div id="r"></div><dialog id="d"></dialog>`;
  const f = $('#s'), submit = () => { const p = new URLSearchParams({ q: f.q.value.trim() }); if (details) p.set('mode', 'details'); else { if (f.lang.value) p.set('lang', f.lang.value); if (f.format.value) p.set('format', f.format.value); } location.hash = '/find?' + p; };
  f.onsubmit = e => { e.preventDefault(); submit(); };
  if (!details) f.lang.onchange = f.format.onchange = () => f.q.value.trim() && submit();
  if (!term) return;
  if (!details) return files($('#r'), term, L, F);
  const R = $('#r'); R.innerHTML = '<p class="muted">Searching…</p>';
  const v = await api('/discover?q=' + e(term)); if (!R.isConnected) return;
  R.innerHTML = v.errors.map(e => `<p class="muted small">${esc(e)}</p>`).join('') + (v.results.map((m, i) => meta(m, m.book_id ? `<a class="btn" href="#/book/${m.book_id}">In library</a>` : `<button data-i="${i}">Find files</button>`)).join('') || '<div class="notice">Nothing found.</div>');
  $$('[data-i]').forEach(x => x.onclick = () => { const m = v.results[x.dataset.i], D = $('#d'), t = `${m.title.split(':')[0]} ${m.authors?.[0] || ''}`.trim();
    D.innerHTML = `<div class="bar"><h1 class="grow" dir="auto">${esc(m.title)}</h1><button id="x">Close</button></div><div id="fr"></div>`; D.showModal(); $('#x').onclick = () => D.close(); files($('#fr'), t); });
}
/** One list for the open sources, and one for the owner's indexers. */
function files(R, term, language = '', format = '') {
  R.innerHTML = me.sources.map(s => `${me.sources.length > 1 ? `<h2>${esc(s.name)}</h2>` : ''}<div data-src="${s.id}" class="muted" aria-live="polite">Searching…</div>`).join('');
  me.sources.forEach(async s => {
    const el = $(`[data-src="${s.id}"]`, R);
    try {
      const { results: v, errors } = await api('/releases?' + new URLSearchParams({ source: s.id, q: term, language, format }));
      el.className = 'scroll';
      const where = r => esc(r.indexer) + (r.also.length ? `<div class="muted small">also ${esc(r.also.join(', '))}</div>` : '') + (r.seeders != null ? `<div class="muted small">${r.seeders} seeders</div>` : '');
      el.innerHTML = errors.map(e => `<p class="muted small">${esc(e)}</p>`).join('') + (v.length ? `<table><thead><tr><th>Title</th><th>Format</th><th>Size</th><th>Source</th><th></th></tr></thead><tbody>${v.map((r, i) => `<tr ${i > 19 ? 'hidden' : ''}><td class="wide" dir="auto">${https(r.info_url) ? `<a target="_blank" rel="noreferrer" href="${esc(r.info_url)}">${esc(r.title)}</a>` : esc(r.title)}<div class="muted small">${esc([r.author, langName(r.language)].filter(Boolean).join(' · '))}</div></td><td>${esc(r.format.toUpperCase() || '?')}</td><td class="num">${size(r.size)}</td><td>${where(r)}</td><td>${r.book_id ? `<a class="btn" href="#/book/${r.book_id}">In library</a>` : `<button data-g="${esc(r.id)}">${me.acquire ? 'Download' : 'Request'}</button>`}</td></tr>`).join('')}</tbody></table>${v.length > 20 ? `<button class="link more">Show all ${v.length}</button>` : ''}` : `<p class="muted">Nothing found.${language || format ? ' Try any language and format.' : ''}</p>`);
      $('.more', el)?.addEventListener('click', e => { $$('tr[hidden]', el).forEach(t => t.hidden = false); e.target.remove(); });
      $$('[data-g]', el).forEach(b => b.onclick = async () => { const d = await act(b, () => api('/downloads', 'POST', { release_id: b.dataset.g })); if (d) { b.disabled = true; b.textContent = d.status === 'queued' ? 'Queued' : 'Requested'; toast(d.status === 'queued' ? 'Added to Downloads' : 'Sent to an administrator for approval'); } });
    } catch (e) { el.className = 'bad'; el.textContent = e.message; }
  });
}

async function downloads(_, __, live) {
  const names = { requested: 'Waiting for approval', queued: 'Queued', downloading: 'Downloading', importing: 'Adding to library', done: 'Done', failed: 'Failed', cancelled: 'Cancelled', denied: 'Declined' };
  let shown = '';
  const draw = async () => {
    const v = await api('/downloads'); if (!live() || JSON.stringify(v) === shown) return; shown = JSON.stringify(v);
    const b = (d, a, t, c = '') => `<button class="link ${c}" data-a="${d.id}/${a}">${t}</button>`;
    main.innerHTML = `<h1>Downloads</h1><div class="scroll" style="margin-top:1rem"><table><thead><tr><th>Title</th><th>Status</th><th>Added</th><th></th></tr></thead><tbody>${v.map(d => `<tr><td class="wide" dir="auto">${d.book_id ? `<a href="#/book/${d.book_id}">${esc(d.title)}</a>` : esc(d.title)}<div class="muted small">${esc([d.author, d.format.toUpperCase(), size(d.size), me.admin && d.user].filter(Boolean).join(' · '))}</div></td>
      <td class="wide"><span class="${d.status === 'failed' ? 'bad' : d.status === 'done' ? 'good' : ''}">${names[d.status]}${d.status === 'downloading' && d.progress ? ` ${Math.round(d.progress * 100)}%` : ''}</span>${d.status === 'downloading' ? `<div class="meter"><i style="width:${d.progress * 100}%"></i></div>` : ''}<div class="muted small">${esc(d.message)}</div></td><td class="num muted small">${when(d.created)}</td>
      <td><div class="row">${d.status === 'requested' && me.admin ? b(d, 'approve', 'Approve') + b(d, 'deny', 'Decline', 'danger') : ''}${['failed', 'cancelled'].includes(d.status) && me.acquire ? b(d, 'retry', 'Try again') : ''}${['requested', 'queued', 'downloading'].includes(d.status) ? b(d, 'cancel', 'Cancel', 'danger') : ''}${['done', 'failed', 'cancelled', 'denied'].includes(d.status) ? b(d, 'remove', 'Clear') : ''}</div></td></tr>`).join('') || '<tr><td class="muted" colspan="4">No downloads yet. <a href="#/find">Find a book</a>.</td></tr>'}</tbody></table></div>`;
    $$('[data-a]').forEach(x => x.onclick = () => act(x, async () => { await api('/downloads/' + x.dataset.a, 'POST'); await draw(); }));
  };
  await draw(); if (live()) timer = setInterval(() => draw().catch(() => { }), 3000);
}

async function upload() {
  main.innerHTML = `<h1>Upload books</h1><div class="drop" id="z" style="margin-top:1rem"><p>Drop files here, or</p><label class="btn primary">Choose files<input type="file" id="i" multiple hidden></label><p class="muted small">EPUB, PDF, MOBI, AZW3, CBZ, CBR, FB2, DOCX, TXT and more. Details and covers are read from the file.</p></div><table style="margin-top:1rem"><tbody id="l"></tbody></table>`;
  const send = async fs => { for (const f of fs) {
    const tr = document.createElement('tr'); tr.innerHTML = `<td class="wide" dir="auto">${esc(f.name)}</td><td class="wide">Uploading…</td>`; $('#l')?.append(tr);
    const td = tr.lastChild;
    try { const d = new FormData(); d.append('file', f); const r = (await api('/upload', 'POST', d)).results[0];
      td.innerHTML = r.error ? `<span class="bad">${esc(r.error)}</span>` : `<a href="#/book/${r.book_id}">${{ added: 'Added', merged: 'Added to an existing book', duplicate: 'Already in the library' }[r.result]}</a>`; }
    catch (e) { td.innerHTML = `<span class="bad">${esc(e.message)}</span>`; } } };
  $('#i').onchange = e => send([...e.target.files]);
  const z = $('#z'); z.ondragover = e => { e.preventDefault(); z.classList.add('over'); }; z.ondragleave = () => z.classList.remove('over'); z.ondrop = e => { e.preventDefault(); z.classList.remove('over'); send([...e.dataTransfer.files]); };
}

async function account(_, __, live) {
  me = await api('/me'); if (!live()) return;
  const o = location.origin;
  main.innerHTML = `<h1>${esc(me.name)}</h1>${me.default_password ? '<div class="notice bad" style="margin-top:1rem">This account still uses Calibre-Web’s default password, so it only works from your home network. Set a new one below.</div>' : ''}
    <h2>Password</h2><form class="fields" id="pw"><input type="hidden" name="username" autocomplete="username" value="${esc(me.name)}"><label><span>Current password</span><input type="password" name="cur" autocomplete="current-password" required></label><label><span>New password (at least 8 characters)</span><input type="password" name="new" autocomplete="new-password" minlength="8" required></label><div><button class="primary">Change password</button></div></form>
    <h2>E-reader email</h2><form class="fields" id="em"><label><span>Books are sent here, for example your Send-to-Kindle address</span><input type="email" ${val('mail', me.ereader_email)}></label><div><button>Save</button></div></form>
    <h2>Reading apps (OPDS)</h2><p>Add this catalogue in KOReader, Moon+ Reader, Librera or another app, and sign in with your library username and password.</p><p><code>${esc(o)}/opds</code></p>
    <h2>KOReader progress sync</h2><p>In KOReader, set the custom sync server to <code>${esc(o)}/kosync</code>, then log in as <b>${esc(me.name)}</b> with this separate sync password.</p><form class="row" id="ko"><input type="password" name="p" minlength="8" aria-label="Sync password" placeholder="${me.has_kosync ? 'New sync password' : 'Choose a sync password'}" autocomplete="off" required><button>Save</button></form>
    <h2>API key</h2><p>For scripts and apps, sent as the <code>X-Api-Key</code> header. It can do everything your account can.</p><div class="row"><button id="k">${me.has_api_key ? 'Replace key' : 'Create key'}</button>${me.has_api_key ? '<button id="kd" class="danger">Delete key</button>' : ''}</div><p id="kv"></p>`;
  const save = (f, b, m) => { f.onsubmit = e => { e.preventDefault(); act($('button', f), async () => { const r = await api('/me', 'PUT', b(f)); if (r.signed_out) location.href = '/login'; else toast(m); }); }; };
  save($('#pw'), f => ({ current_password: f.cur.value, new_password: f.new.value }));
  save($('#em'), f => ({ ereader_email: f.mail.value }), 'Saved'); save($('#ko'), f => ({ kosync_password: f.p.value }), 'Sync password saved');
  $('#k').onclick = e => act(e.target, async () => { $('#kv').innerHTML = `Copy it now, it is shown only once:<br><code>${esc((await api('/me/api-key', 'POST')).api_key)}</code>`; });
  if ($('#kd')) $('#kd').onclick = e => act(e.target, async () => { await api('/me/api-key', 'DELETE'); go(); });
}

const ROLES = [[1, 'Administrator'], [2, 'Read and download'], [4, 'Upload'], [8, 'Edit'], [128, 'Delete'], [4096, 'Download new books without approval']];
async function admin(_, __, live) {
  main.innerHTML = '<p class="muted">Loading…</p>';
  const [s, us, st, dup, tr, fd] = await Promise.all(['/admin/status', '/admin/users', '/admin/settings', '/admin/duplicates', '/admin/trash', '/admin/feeds'].map(p => api(p))); if (!live()) return;
  const S = st.settings, D = st.defaults, mark = v => `<span class="${v === 'ok' ? 'good' : v === 'not set up' || v === 'not installed' ? 'muted' : 'bad'}">${esc(v === 'ok' ? 'Working' : v)}</span>`;
  const f = (l, k, x = '') => `<label><span>${l}</span><input ${val(k, S[k] === true || S[k] === false ? '' : S[k])} placeholder="${esc(S[k] === true ? 'Saved. Leave blank to keep it' : D[k] || '')}" ${x}></label>`;
  main.innerHTML = `<h1>Admin</h1><dl><dt>Books</dt><dd>${s.books}</dd><dt>Free space</dt><dd>${size(s.free_bytes)}</dd><dt>Prowlarr</dt><dd>${mark(s.checks.prowlarr)}</dd><dt>qBittorrent</dt><dd>${mark(s.checks.qbittorrent)}</dd><dt>Downloads folder</dt><dd>${mark(s.checks.downloads_folder)}</dd><dt>Format converter</dt><dd>${mark(s.checks.converter)}</dd></dl>
    ${s.loose.length ? `<div class="notice"><p>${s.loose.length} book ${s.loose.length === 1 ? 'file is' : 'files are'} in the library folder but not in the Calibre database, so ${s.loose.length === 1 ? 'it does' : 'they do'} not show up:</p><ul>${s.loose.slice(0, 20).map(x => `<li dir="auto">${esc(x)}</li>`).join('')}</ul><button class="primary" id="ad">Add to library</button></div>` : ''}
    ${s.missing.length ? `<div class="notice bad">Missing from disk: ${s.missing.map(m => `<a href="#/book/${m.id}">${esc(m.title)}</a> (${esc(m.format)})`).join(', ')}</div>` : ''}
    <h2>Accounts</h2><div class="scroll"><table><tbody>${us.map(u => `<tr><td><b>${esc(u.name)}</b>${u.default_password ? '<div class="small bad">Default password</div>' : ''}</td><td>${ROLES.map(([b, n]) => `<label class="row small"><input type="checkbox" data-u="${u.id}" value="${b}" ${u.role & b ? 'checked' : ''}>${n}</label>`).join('')}</td><td><div class="row"><button data-p="${u.id}" data-n="${esc(u.name)}">Set password</button>${u.id !== me.id ? `<button class="danger" data-x="${u.id}" data-n="${esc(u.name)}">Delete</button>` : ''}</div></td></tr>`).join('')}</tbody></table></div>
    <form class="row" id="nu" style="margin-top:1rem"><input name="name" placeholder="Username" aria-label="Username" autocomplete="off" required><input name="password" type="password" placeholder="Password" aria-label="Password" autocomplete="new-password" minlength="8" required><button>Add account</button></form>
    <h2>Book catalogues (OPDS)</h2><p class="muted small">Searched together with the built-in sources. Any OPDS 1 catalogue works, such as Standard Ebooks, a publisher, or another Calibre-Web or RustedLibrary.</p>
    ${fd.length ? `<table><tbody>${fd.map(x => `<tr><td class="wide" dir="auto"><b>${esc(x.name)}</b><div class="muted small">${esc(x.url)}${x.login ? ' · signed in' : ''}</div></td><td><button class="link danger" data-fd="${x.id}">Remove</button></td></tr>`).join('')}</tbody></table>` : ''}
    <form class="fields" id="fa"><div class="two"><label><span>Name</span><input name="name" autocomplete="off" required></label><label><span>Catalogue address</span><input name="url" type="url" placeholder="https://" required></label></div><div class="two"><label><span>Username (if needed)</span><input name="user" autocomplete="off"></label><label><span>Password</span><input name="password" type="password" autocomplete="off"></label></div><div><button>Add catalogue</button></div></form>
    <h2>Settings</h2><form class="fields" id="se"><label class="check"><input type="checkbox" name="auto_convert" ${S.auto_convert === '0' ? '' : 'checked'}><span>Make an EPUB copy of new MOBI, AZW3, FB2 and DOCX books</span></label>
      ${f('Prowlarr address', 'prowlarr_url')}${f('Prowlarr API key (not needed when its config file is mounted)', 'prowlarr_key', 'type="password" autocomplete="off"')}
      ${f('qBittorrent address', 'qbittorrent_url')}<div class="two">${f('qBittorrent username (blank if it trusts this server)', 'qbittorrent_user', 'autocomplete="off"')}${f('qBittorrent password', 'qbittorrent_password', 'type="password" autocomplete="off"')}</div>${f('Folder for book downloads, as qBittorrent sees it', 'qbittorrent_path')}
      ${f('OpenAlex key (optional: a free key allows more open-access searches a day)', 'openalex_key', 'type="password" autocomplete="off"')}
      <div class="two">${f('Mail server', 'smtp_host')}${f('Port', 'smtp_port', 'type="number"')}</div><div class="two">${f('Mail username', 'smtp_user', 'autocomplete="off"')}${f('Mail password', 'smtp_password', 'type="password" autocomplete="off"')}</div><div class="two">${f('Sender address', 'smtp_from', 'type="email"')}<label><span>Encryption</span><select name="smtp_tls">${[['starttls', 'STARTTLS (587)'], ['tls', 'TLS (465)'], ['none', 'None']].map(([v, t]) => `<option value="${v}" ${S.smtp_tls === v ? 'selected' : ''}>${t}</option>`).join('')}</select></label></div><div><button class="primary">Save settings</button></div></form>
    ${dup.length ? `<h2>Possible duplicates</h2>${dup.map(g => `<p dir="auto">${g.map(b => `<a href="#/book/${b.id}">${esc(b.title)}</a> <span class="muted small">${b.formats.map(x => x.format.toUpperCase() + ' ' + size(x.size)).join(', ')}</span>`).join(' · ')}</p>`).join('')}` : ''}
    ${tr.length ? `<h2>Trash</h2><p class="muted small">Emptied after two weeks.</p><table><tbody>${tr.map(b => `<tr><td class="wide" dir="auto">${esc(b.title)}<div class="muted small">${esc(b.authors.join(', '))}</div></td><td><button data-r="${b.id}">Restore</button></td></tr>`).join('')}</tbody></table>` : ''}
    <h2>Activity</h2><div class="scroll"><table><tbody>${s.events.map(e => `<tr><td class="num muted small">${when(e.ts)}</td><td class="wide ${e.level === 'error' ? 'bad' : ''}" dir="auto">${esc(e.message)}</td></tr>`).join('')}</tbody></table></div>`;
  if ($('#ad')) $('#ad').onclick = e => act(e.target, async () => { e.target.textContent = 'Adding…'; const r = (await api('/admin/adopt', 'POST')).results, bad = r.filter(x => x.error); toast(bad.length ? `${bad.length} could not be added: ${bad[0].error}` : `${r.length} added`); go(); });
  $$('[data-u]').forEach(c => c.onchange = async () => { const role = $$(`[data-u="${c.dataset.u}"]`).reduce((a, x) => a | (x.checked ? +x.value : 0), 0); try { await api('/admin/users/' + c.dataset.u, 'PUT', { role }); toast('Saved'); } catch (e) { c.checked = !c.checked; toast(e.message); } });
  $$('[data-p]').forEach(x => x.onclick = () => { const D = document.createElement('dialog'); D.style.width = 'min(420px,94vw)'; D.innerHTML = `<form class="fields"><h1>New password for ${esc(x.dataset.n)}</h1><label><span>At least 8 characters</span><input type="password" name="p" minlength="8" autocomplete="new-password" required></label><div class="row"><button class="primary">Save</button><button type="button">Cancel</button></div></form>`; main.append(D); D.showModal(); $('[type=button]', D).onclick = () => D.remove(); $('form', D).onsubmit = e => { e.preventDefault(); act($('.primary', D), async () => { await api('/admin/users/' + x.dataset.p, 'PUT', { password: e.target.p.value }); D.remove(); toast('Password changed'); }); }; });
  $$('[data-x]').forEach(x => x.onclick = () => confirm(`Delete the account “${x.dataset.n}”, with its shelves and reading progress? This cannot be undone.`) && act(x, async () => { await api('/admin/users/' + x.dataset.x, 'DELETE'); go(); }));
  $$('[data-r]').forEach(x => x.onclick = () => act(x, async () => { await api(`/admin/trash/${x.dataset.r}/restore`, 'POST'); toast('Restored'); go(); }));
  $$('[data-fd]').forEach(x => x.onclick = () => act(x, async () => { await api('/admin/feeds/' + x.dataset.fd, 'DELETE'); go(); }));
  $('#fa').onsubmit = e => { e.preventDefault(); act($('button', e.target), async () => { const r = await api('/admin/feeds', 'POST', Object.fromEntries(new FormData(e.target))); toast('Catalogue added: ' + r.search); go(); }); };
  $('#nu').onsubmit = e => { e.preventDefault(); act($('button', e.target), async () => { await api('/admin/users', 'POST', { name: e.target.name.value, password: e.target.password.value, role: 2 }); go(); }); };
  $('#se').onsubmit = e => { e.preventDefault(); act($('.primary', e.target), async () => { const b = Object.fromEntries(new FormData(e.target)); b.auto_convert = e.target.auto_convert.checked ? '1' : '0'; for (const k of ['prowlarr_key', 'qbittorrent_password', 'smtp_password', 'openalex_key']) if (!b[k]) delete b[k]; await api('/admin/settings', 'PUT', b); me = await api('/me'); toast('Settings saved'); go(); }); };
}

$('#out').onclick = () => act(null, async () => { await api('/logout', 'POST'); location.href = '/login'; });
api('/me').then(m => { me = m; addEventListener('hashchange', () => { scrollTo(0, 0); go(); }); go(); }).catch(e => main.textContent = e.message);
