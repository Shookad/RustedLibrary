'use strict';
const $ = i => document.getElementById(i), id = location.pathname.split('/').pop(), V = $('v');
const show = (...a) => a.forEach(i => $(i).hidden = false);
const fail = m => { V.innerHTML = '<p style="padding:2rem"></p>'; V.firstChild.textContent = m; };
let pending, t;
/** Save the reading position, at most once every couple of seconds. */
function save(position, percent) {
  pending = { position: String(position), percent, status: percent >= .995 ? 'read' : 'reading' };
  $('pc').textContent = Math.round(percent * 100) + '%'; clearTimeout(t); t = setTimeout(flush, 1500);
}
function flush() {
  if (!pending) return; const b = JSON.stringify(pending); pending = null;
  fetch(`/api/books/${id}/reading`, { method: 'PUT', keepalive: true, headers: { 'Content-Type': 'application/json', 'X-Requested-With': 'rl' }, body: b });
}
addEventListener('pagehide', flush); document.addEventListener('visibilitychange', () => document.hidden && flush());
function keys(prev, next, d = document) { d.addEventListener('keydown', e => { if (e.key === 'ArrowLeft') prev(); if (e.key === 'ArrowRight') next(); }); }

(async () => {
  const r = await fetch('/api/books/' + id); if (r.status === 401) return location.href = '/login';
  if (!r.ok) return fail('This book was not found.');
  const b = await r.json(), has = f => b.formats.some(x => x.format === f);
  $('b').href = '/#/book/' + id; $('t').textContent = b.title; document.title = b.title;
  if (has('epub')) return epub(b);
  if (b.formats.some(f => ['cbz', 'cbr', 'cb7'].includes(f.format))) return comic(b);
  if (has('pdf')) { V.innerHTML = `<iframe title="Book" style="height:100%" src="/api/books/${id}/file/pdf?inline"></iframe>`; if (b.status === 'unread') { save(b.position, 0); } return; }
  fail('This format cannot be read in the browser. Download it, or convert it to EPUB.');
})().catch(e => fail('Could not open this book: ' + e.message));

async function epub(b) {
  const data = await (await fetch(`/api/books/${id}/file/epub`)).arrayBuffer();
  const book = ePub(data), rtl = b.languages.some(l => ['ara', 'heb', 'fas', 'urd'].includes(l));
  const view = book.renderTo(V, { width: '100%', height: '100%', spread: 'auto', flow: 'paginated' });
  if (rtl) await book.ready, view.direction('rtl');
  const dark = matchMedia('(prefers-color-scheme:dark)').matches;
  if (dark) view.themes.override('color', '#ece6df'), view.themes.override('background', '#211e1b');
  let fs = +localStorage.fs || 100; const size = d => { fs = Math.min(220, Math.max(60, fs + d)); localStorage.fs = fs; view.themes.fontSize(fs + '%'); }; size(0);
  try { await view.display(b.position.startsWith('epubcfi') ? b.position : undefined); } catch { await view.display(); }
  show('p', 'n', 'sm', 'lg'); const prev = () => view.prev(), next = () => view.next();
  $('p').onclick = prev; $('n').onclick = next; $('sm').onclick = () => size(-10); $('lg').onclick = () => size(10);
  const left = rtl ? next : prev, right = rtl ? prev : next;
  keys(left, right); view.on('keydown', e => { if (e.key === 'ArrowLeft') left(); if (e.key === 'ArrowRight') right(); });
  let x; view.on('touchstart', e => x = e.changedTouches[0].screenX); view.on('touchend', e => { const d = e.changedTouches[0].screenX - x; if (d > 50) left(); if (d < -50) right(); });
  const nav = await book.loaded.navigation;
  if (nav.toc.length) { const flat = (a, n = 0) => a.flatMap(c => [[c.href, '\u00a0'.repeat(n * 2) + c.label.trim()], ...flat(c.subitems || [], n + 1)]); for (const [h, l] of flat(nav.toc)) $('toc').add(new Option(l, h)); show('toc'); $('toc').onchange = e => view.display(e.target.value); }
  let ready = false;
  view.on('relocated', l => { if (ready) save(l.start.cfi, l.atEnd ? 1 : book.locations.percentageFromCfi(l.start.cfi) || 0); });
  await book.locations.generate(1200); ready = true; const l = view.currentLocation(); if (l?.start) save(l.start.cfi, l.atEnd ? 1 : book.locations.percentageFromCfi(l.start.cfi) || 0);
}

async function comic(b) {
  const { pages } = await (await fetch(`/api/books/${id}/pages`)).json(); if (!pages) return fail('No pages were found in this file.');
  let n = Math.min(+b.position || 0, pages - 1); const img = new Image(); V.append(img);
  const go = d => { n = Math.min(pages - 1, Math.max(0, n + d)); img.alt = `Page ${n + 1}`; img.src = `/api/books/${id}/pages/${n}`; if (n + 1 < pages) new Image().src = `/api/books/${id}/pages/${n + 1}`; save(n, (n + 1) / pages); $('pc').textContent = `${n + 1} / ${pages}`; };
  show('p', 'n'); $('p').onclick = () => go(-1); $('n').onclick = () => go(1); keys(() => go(-1), () => go(1)); go(0);
}
