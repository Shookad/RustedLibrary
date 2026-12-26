const $ = i => document.getElementById(i);
let setup = false;
fetch('/api/version').then(r => r.json()).then(v => {
  setup = v.needs_setup;
  if (setup) { $('intro').textContent = 'Create the first administrator account.'; $('go').textContent = 'Create account'; }
});
const post = (p, b) => fetch(p, { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Requested-With': 'rl' }, body: JSON.stringify(b) })
  .then(async r => { if (!r.ok) throw Error((await r.json().catch(() => ({}))).error || 'Could not sign in'); });
$('f').onsubmit = async e => {
  e.preventDefault(); $('err').textContent = ''; $('go').disabled = true;
  const b = Object.fromEntries(new FormData(e.target));
  try { if (setup) await post('/api/setup', b); await post('/api/login', b); location.href = '/' + location.hash; }
  catch (x) { $('err').textContent = x.message; $('go').disabled = false; }
};
