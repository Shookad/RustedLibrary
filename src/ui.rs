pub const INDEX_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<title>RustedLibrary</title>
<style>
  :root {
    --bg: #0f1117;
    --panel: #171a23;
    --border: #262b38;
    --text: #e6e9f2;
    --muted: #8b93a7;
    --accent: #e06c38;
    --accent-hover: #f07e4a;
  }
  * { box-sizing: border-box; }
  body { margin: 0; font-family: system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--text); }
  header { display: flex; align-items: center; justify-content: space-between; padding: 14px 24px; background: var(--panel); border-bottom: 1px solid var(--border); flex-wrap: wrap; gap: 12px; }
  .brand { font-size: 1.2rem; font-weight: 700; display: flex; align-items: center; gap: 8px; }
  .brand span { color: var(--accent); }
  nav { display: flex; gap: 8px; }
  nav button { background: transparent; color: var(--muted); border: 1px solid transparent; padding: 7px 14px; border-radius: 8px; cursor: pointer; font-weight: 500; }
  nav button.active, nav button:hover { color: var(--text); background: #222634; border-color: var(--border); }
  main { max-width: 1180px; margin: 24px auto; padding: 0 20px; }
  .toolbar { display: flex; gap: 10px; margin-bottom: 18px; flex-wrap: wrap; }
  input[type="text"], input[type="search"] { flex: 1; min-width: 220px; background: var(--panel); border: 1px solid var(--border); color: var(--text); padding: 10px 14px; border-radius: 8px; font-size: 0.95rem; }
  .btn { background: var(--accent); color: #fff; border: none; padding: 9px 15px; border-radius: 8px; cursor: pointer; font-weight: 600; text-decoration: none; display: inline-flex; align-items: center; gap: 6px; font-size: 0.88rem; }
  .btn:hover { background: var(--accent-hover); }
  .btn-ghost { background: #222634; color: var(--text); border: 1px solid var(--border); }
  .btn-ghost:hover { background: #2c3244; }
  .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(260px, 1fr)); gap: 16px; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 12px; padding: 16px; display: flex; flex-direction: column; justify-content: space-between; gap: 12px; }
  .card h3 { margin: 0 0 6px; font-size: 1rem; line-height: 1.35; word-break: break-word; }
  .meta { font-size: 0.82rem; color: var(--muted); display: flex; gap: 8px; flex-wrap: wrap; }
  .badge { background: #252b3b; color: #c7cde0; padding: 2px 8px; border-radius: 999px; font-size: 0.72rem; text-transform: uppercase; font-weight: 600; }
  .actions { display: flex; gap: 8px; flex-wrap: wrap; }
  .hidden { display: none; }
  .stats { font-size: 0.85rem; color: var(--muted); }
  .upload-box { background: var(--panel); border: 2px dashed var(--border); border-radius: 12px; padding: 36px; text-align: center; }
  .cover { width: 100%; height: 180px; object-fit: cover; border-radius: 8px; background: #1e2230; }
  .table { width: 100%; border-collapse: collapse; background: var(--panel); border-radius: 12px; overflow: hidden; border: 1px solid var(--border); }
  .table th, .table td { padding: 12px 14px; text-align: left; border-bottom: 1px solid var(--border); font-size: 0.9rem; }
  .table th { color: var(--muted); font-weight: 600; font-size: 0.8rem; text-transform: uppercase; }
</style>
</head>
<body>
<header>
  <div class="brand">🦀 <span>Rusted</span>Library</div>
  <nav>
    <button id="tab-library" class="active" onclick="showTab('library')">Library</button>
    <button id="tab-discover" onclick="showTab('discover')">Discover</button>
    <button id="tab-requests" onclick="showTab('requests')">Requests</button>
    <button id="tab-upload" onclick="showTab('upload')">Upload</button>
  </nav>
  <div class="stats">
    <a class="btn btn-ghost" href="/opds" target="_blank">OPDS Feed</a>
  </div>
</header>
<main>
  <section id="view-library">
    <div class="toolbar">
      <input id="lib-search" type="search" placeholder="Search library (English or العربية)..." oninput="loadBooks()"/>
      <button class="btn btn-ghost" onclick="rescanLibrary()">Rescan</button>
    </div>
    <div id="lib-count" class="stats" style="margin-bottom:12px;"></div>
    <div id="lib-grid" class="grid"></div>
  </section>

  <section id="view-discover" class="hidden">
    <div class="toolbar">
      <input id="disc-search" type="search" placeholder="Search OpenLibrary for books..." onkeydown="if(event.key==='Enter')searchDiscover()"/>
      <button class="btn" onclick="searchDiscover()">Search</button>
    </div>
    <div id="disc-grid" class="grid"></div>
  </section>

  <section id="view-requests" class="hidden">
    <table class="table">
      <thead><tr><th>Title</th><th>Author</th><th>ISBN</th><th>Source</th><th>Status</th></tr></thead>
      <tbody id="req-body"></tbody>
    </table>
  </section>

  <section id="view-upload" class="hidden">
    <div class="upload-box">
      <h2 style="margin-top:0;">Upload Book to Library</h2>
      <p class="stats">Supports EPUB, PDF, MOBI, AZW3, CBZ, CBR, KEPUB</p>
      <input id="file-input" type="file" accept=".epub,.pdf,.mobi,.azw3,.cbz,.cbr,.kepub" style="margin:14px 0;"/>
      <br/>
      <button class="btn" onclick="uploadBook()">Upload &amp; Index</button>
      <div id="upload-status" class="stats" style="margin-top:12px;"></div>
    </div>
  </section>
</main>
<script>
function showTab(name) {
  for (const t of ['library','discover','requests','upload']) {
    document.getElementById('view-' + t).classList.toggle('hidden', t !== name);
    document.getElementById('tab-' + t).classList.toggle('active', t === name);
  }
  if (name === 'library') loadBooks();
  if (name === 'requests') loadRequests();
}
function fmtSize(b) {
  if (b < 1024) return b + ' B';
  if (b < 1048576) return (b/1024).toFixed(1) + ' KB';
  return (b/1048576).toFixed(1) + ' MB';
}
function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
}
async function loadBooks() {
  const q = document.getElementById('lib-search').value.trim();
  const res = await fetch('/api/books?q=' + encodeURIComponent(q));
  const data = await res.json();
  document.getElementById('lib-count').textContent = `${data.count} book(s) indexed`;
  const grid = document.getElementById('lib-grid');
  grid.innerHTML = data.results.map(b => `
    <div class="card">
      <div>
        ${b.has_cover ? `<img class="cover" src="${esc(b.cover_url)}" loading="lazy" alt="" style="margin-bottom:8px;"/>` : ''}
        <h3 dir="auto">${esc(b.title)}</h3>
        <div class="meta">
          <span>${esc(b.author)}</span>
          <span class="badge">${esc(b.format)}</span>
          <span>${fmtSize(b.file_size)}</span>
          ${b.series ? `<span>${esc(b.series)} #${b.series_index}</span>` : ''}
        </div>
        ${b.tags ? `<div class="meta" style="margin-top:6px;">${b.tags.split(',').map(t => `<span class="badge">${esc(t.trim())}</span>`).join('')}</div>` : ''}
      </div>
      <div class="actions">
        <a class="btn" href="/api/books/${b.id}/download">Download</a>
        ${b.format === 'pdf' ? `<a class="btn btn-ghost" href="/api/books/${b.id}/read" target="_blank">Read</a>` : ''}
        ${b.format === 'epub' ? `<a class="btn btn-ghost" href="/api/books/${b.id}/kepub">KEPUB</a>` : ''}
        <button class="btn btn-ghost" onclick="deleteBook(${b.id})">Delete</button>
      </div>
    </div>
  `).join('');
}
async function rescanLibrary() {
  await fetch('/api/scan', { method: 'POST' });
  loadBooks();
}
async function deleteBook(id) {
  if (!confirm('Remove this book entry from RustedLibrary?')) return;
  await fetch('/api/books/' + id, { method: 'DELETE' });
  loadBooks();
}
async function searchDiscover() {
  const q = document.getElementById('disc-search').value.trim();
  if (!q) return;
  const grid = document.getElementById('disc-grid');
  grid.innerHTML = '<div class="stats">Searching OpenLibrary...</div>';
  const res = await fetch('/api/search?q=' + encodeURIComponent(q));
  const data = await res.json();
  grid.innerHTML = data.results.map(b => `
    <div class="card">
      <div>
        ${b.cover_url ? `<img class="cover" src="${esc(b.cover_url)}" loading="lazy" alt=""/>` : ''}
        <h3 dir="auto" style="margin-top:8px;">${esc(b.title)}</h3>
        <div class="meta"><span>${esc(b.author)}</span>${b.year ? `<span>${b.year}</span>` : ''}</div>
      </div>
      <div class="actions">
        <button class="btn" onclick='requestBook(${JSON.stringify({title:b.title,author:b.author,isbn:b.isbn,source:b.source}).replace(/'/g,"&#39;")})'>Request</button>
      </div>
    </div>
  `).join('') || '<div class="stats">No results found.</div>';
}
async function requestBook(payload) {
  await fetch('/api/requests', { method: 'POST', headers: {'Content-Type':'application/json'}, body: JSON.stringify(payload) });
  alert('Added to Requests queue!');
}
async function loadRequests() {
  const res = await fetch('/api/requests');
  const rows = await res.json();
  document.getElementById('req-body').innerHTML = rows.map(r => `
    <tr><td dir="auto">${esc(r.title)}</td><td>${esc(r.author)}</td><td>${esc(r.isbn)}</td><td>${esc(r.source)}</td><td><span class="badge">${esc(r.status)}</span></td></tr>
  `).join('') || '<tr><td colspan="5" class="stats">No requests yet.</td></tr>';
}
async function uploadBook() {
  const inp = document.getElementById('file-input');
  if (!inp.files.length) return;
  const fd = new FormData();
  fd.append('file', inp.files[0]);
  document.getElementById('upload-status').textContent = 'Uploading...';
  const res = await fetch('/api/upload', { method: 'POST', body: fd });
  const data = await res.json();
  document.getElementById('upload-status').textContent = data.status === 'uploaded' ? `Uploaded & indexed: ${data.filename}` : (data.error || 'Upload failed');
  if (data.status === 'uploaded') { inp.value = ''; loadBooks(); }
}
loadBooks();
</script>
</body>
</html>
"##;
