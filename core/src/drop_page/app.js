// Ferry's share page: send files to the device that showed this link (its owner accepts first),
// and download what it shares. The key in the link goes with every request.
const key = new URLSearchParams(location.search).get('k') || '';
const $ = (id) => document.getElementById(id);
const q = (path, extra = '') => `${path}?k=${encodeURIComponent(key)}${extra}`;
let deviceName = 'this device';

function bytes(n) {
  const u = ['KB', 'MB', 'GB', 'TB'];
  if (n < 1000) return `${n} bytes`;
  let v = n / 1000, i = 0;
  while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
  return `${v < 10 ? v.toFixed(1) : v.toFixed(0)} ${u[i]}`;
}

function row(text, sub) {
  const li = document.createElement('li');
  const s = document.createElement('span');
  s.textContent = text;
  if (sub) { const m = document.createElement('div'); m.className = 'muted'; m.textContent = sub; s.append(m); }
  li.append(s);
  return li;
}

async function info() {
  const r = await fetch(q('/api/info'));
  if (!r.ok) return;
  const i = await r.json();
  deviceName = i.name;
  $('title').textContent = `Send to ${i.name}`;
  document.title = `Ferry: ${i.name}`;
  const ul = $('shared');
  ul.replaceChildren();
  i.shared.forEach((f, n) => {
    const li = row(f.name, bytes(f.size));
    const a = document.createElement('a');
    a.href = q('/api/file', `&i=${n}`);
    a.textContent = 'Download';
    a.setAttribute('download', f.name);
    li.append(a);
    ul.append(li);
  });
  $('sharedBox').hidden = i.shared.length === 0;
}

$('files').onchange = () => {
  const files = [...$('files').files];
  $('chosen').replaceChildren(...files.map((f) => row(f.name, bytes(f.size))));
  $('send').disabled = files.length === 0;
};

function upload(id, i, file, bar) {
  return new Promise((resolve, reject) => {
    const x = new XMLHttpRequest();
    x.open('PUT', q('/api/upload', `&o=${id}&i=${i}`));
    x.upload.onprogress = (e) => { if (e.lengthComputable) bar.value = e.loaded / e.total; };
    x.onload = () => (x.status === 200 ? resolve(JSON.parse(x.responseText)) : reject(new Error(JSON.parse(x.responseText || '{}').error || `error ${x.status}`)));
    x.onerror = () => reject(new Error('The connection broke.'));
    x.send(file);
  });
}

$('send').onclick = async () => {
  const files = [...$('files').files];
  if (!files.length) return;
  $('send').disabled = true;
  $('status').textContent = `Waiting for ${deviceName} to accept…`;
  let id;
  try {
    const r = await fetch(q('/api/offer'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ from: $('from').value, files: files.map((f) => ({ name: f.name, size: f.size })) }),
    });
    const a = await r.json();
    if (!r.ok) throw new Error(a.error || `error ${r.status}`);
    id = a.id;
  } catch (e) {
    $('status').textContent = String(e.message || e);
    $('send').disabled = false;
    return;
  }
  const ul = $('chosen');
  ul.replaceChildren();
  let ok = 0;
  for (let i = 0; i < files.length; i++) {
    const li = row(files[i].name, bytes(files[i].size));
    const bar = document.createElement('progress');
    bar.max = 1; bar.value = 0;
    li.querySelector('span').append(bar);
    ul.append(li);
    $('status').textContent = `Sending ${i + 1} of ${files.length}…`;
    try {
      await upload(id, i, files[i], bar);
      bar.value = 1;
      ok++;
    } catch (e) {
      bar.remove();
      li.querySelector('.muted').textContent = String(e.message || e);
    }
  }
  $('status').textContent = ok === files.length ? `Sent. ${deviceName} has ${ok === 1 ? 'it' : 'them'}.` : `${ok} of ${files.length} sent.`;
  $('files').value = '';
};

info();
setInterval(info, 5000);
