import http from 'node:http';
import { spawn } from 'node:child_process';
import fs from 'node:fs/promises';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

const data = process.argv[2] || path.join(process.env.APPDATA, 'horizon', 'horizon-mod-data', 'musica');
const token = randomBytes(24).toString('hex');
const page = await fs.readFile(new URL('./player.html', import.meta.url), 'utf8');
const requestFile = path.join(data, 'youtube-request.txt');
const stateFile = path.join(data, 'youtube-state.txt');
const pasteFile = path.join(data, 'youtube-paste.txt');
let origin, origins = [], sequence = Date.now(), lastSearch = 0, retryUntil = 0;
const cache = new Map();
const clean = value => String(value ?? '').replace(/[\r\n\t]/g, ' ').slice(0, 120);
function normalizedVideo(value) {
  if (typeof value !== 'string' || value.length > 512) return null;
  try {
    const url = new URL(value.trim());
    if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password || url.port) return null;
    let id;
    if (url.hostname === 'youtu.be') id = url.pathname.slice(1);
    else if (['youtube.com', 'www.youtube.com', 'm.youtube.com', 'music.youtube.com'].includes(url.hostname) && url.pathname === '/watch') id = url.searchParams.get('v');
    if (!id || !/^[A-Za-z0-9_-]{11}$/.test(id)) return null;
    return 'https://www.youtube.com/watch?v=' + id;
  } catch { return null; }
}
async function writeAtomic(file, output) {
  await fs.mkdir(data, {recursive:true});
  const temp = file + '.' + randomBytes(4).toString('hex') + '.tmp';
  try {
    await fs.writeFile(temp, output, 'utf8');
    // Horizon may briefly hold the destination open on Windows. Retry the atomic rename.
    for (let attempt = 0; ; attempt++) {
      try { await fs.rename(temp, file); break; }
      catch (error) {
        if (!['EPERM','EACCES','EBUSY'].includes(error.code) || attempt >= 5) throw error;
        await delay(20 + attempt * 20);
      }
    }
  } finally { await fs.rm(temp, {force:true}); }
}
async function request() {
  try {
    const stat = await fs.stat(requestFile);
    if (Date.now() - stat.mtimeMs > 3500 || stat.size > 256) return null;
    const raw = await fs.readFile(requestFile, 'utf8');
    const match = /^1\t([0-9]+-[0-9]+)\t([A-Za-z0-9_-]{11})\r?\n$/.exec(raw);
    return match ? { key: match[1], video: match[2] } : null;
  } catch { return null; }
}
async function lyrics(query) {
  const artist = clean(query.artist), track = clean(query.track);
  if (!artist || !track) throw Error('Escribe artista y canción.');
  const duration = Math.round(Number(query.duration));
  const params = new URLSearchParams({ artist_name: artist, track_name: track });
  const search = new URLSearchParams(params);
  if (Number.isFinite(duration) && duration > 0) params.set('duration', String(duration));
  const cacheKey = params.toString();
  if (cache.has(cacheKey)) return cache.get(cacheKey);
  if (Date.now() < retryUntil) throw Error('LRCLIB está ocupado. Reintenta en ' + Math.ceil((retryUntil-Date.now())/1000) + ' s.');
  if (Date.now() - lastSearch < 1500) throw Error('Espera un momento antes de buscar otra vez.');
  lastSearch = Date.now();
  const fetchApi = async (endpoint, args) => {
    const response = await fetch('https://lrclib.net/api/' + endpoint + '?' + args, {
      headers: { 'User-Agent': 'Show-the-Lyrics-Horizon/1.26.0 (https://github.com/redere1234/show-the-lyrics-horizon)' },
      signal: AbortSignal.timeout(10000),
    });
    if (response.status === 404) return null;
    if (response.status === 429) {
      const retry = response.headers.get('retry-after');
      const milliseconds = retry && /^\d+$/.test(retry) ? Number(retry)*1000 : Date.parse(retry)-Date.now();
      retryUntil = Date.now() + (Number.isFinite(milliseconds) && milliseconds > 0 ? milliseconds : 60000);
      throw Error('LRCLIB está ocupado. Reintenta en ' + Math.ceil((retryUntil-Date.now())/1000) + ' s.');
    }
    if (!response.ok) throw Error('LRCLIB returned HTTP ' + response.status);
    return response.json();
  };
  const exact = await fetchApi('get', params);
  const results = exact?.syncedLyrics || exact?.instrumental ? [exact] : (await fetchApi('search', search) || []);
  if (!Array.isArray(results)) throw Error('Invalid LRCLIB response.');
  const list = results.slice(0, 40).map(r => ({ track: clean(r.trackName), artist: clean(r.artistName), duration: r.duration, instrumental: !!r.instrumental, lrc: typeof r.syncedLyrics === 'string' ? r.syncedLyrics.slice(0, 100000) : '' }));
  if (cache.size >= 24) cache.delete(cache.keys().next().value);
  cache.set(cacheKey, list);
  return list;
}
// 1.26.1: other uploads of the same song, for videos whose owner forbids embedding
// (YouTube errors 101/150). Read from YouTube's public search page; no API key.
async function alternatives(query, exclude) {
  const q = clean(query).slice(0, 100);
  if (!q) return [];
  const response = await fetch('https://www.youtube.com/results?search_query=' + encodeURIComponent(q), {
    headers: { 'User-Agent': 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)', 'Accept-Language': 'es,en;q=0.8' },
    signal: AbortSignal.timeout(10000),
  });
  if (!response.ok) return [];
  const html = (await response.text()).slice(0, 3_000_000);
  const ids = [];
  for (const m of html.matchAll(/"videoId":"([A-Za-z0-9_-]{11})"/g)) {
    if (m[1] !== exclude && !ids.includes(m[1])) ids.push(m[1]);
    if (ids.length >= 8) break;
  }
  return ids;
}
const server = http.createServer(async (req, res) => {
  res.setHeader('Cache-Control', 'no-store');
  const json = (body, status = 200) => { res.writeHead(status, {'Content-Type':'application/json'}); res.end(JSON.stringify(body)); };
  try {
    const requestOrigin = origins.find(o => new URL(o).host === req.headers.host);
    if (!requestOrigin || (req.headers.origin && req.headers.origin !== requestOrigin)) return json({error:'Origin rejected'}, 403);
    const url = new URL(req.url, requestOrigin);
    if (url.pathname === '/' + token && req.method === 'GET') {
      res.writeHead(200, {'Content-Type':'text/html; charset=utf-8','Referrer-Policy':'strict-origin-when-cross-origin'});
      return res.end(page.replaceAll('__TOKEN__', token));
    }
    if (!url.pathname.startsWith('/' + token + '/')) return json({error:'Invalid session'}, 403);
    const route = url.pathname.slice(token.length + 2);
    if (route === 'request' && req.method === 'GET') return json(await request());
    if (req.method !== 'POST' || req.headers.origin !== requestOrigin) return json({error:'Invalid request'}, 403);
    let body = '';
    for await (const chunk of req) { body += chunk; if (body.length > 200000) return json({error:'Too large'}, 413); }
    const input = JSON.parse(body);
    if (route === 'stage') {
      const url = normalizedVideo(input.url);
      if (!url) return json({error:'Pega un enlace válido de un video de YouTube.'}, 400);
      await writeAtomic(pasteFile, url + '\n');
      return json({ok:true});
    }
    const current = await request();
    if (!current || input.key !== current.key) return json({error:'Expired session'}, 409);
    if (route === 'metadata') {
      const args = new URLSearchParams({url: 'https://www.youtube.com/watch?v=' + current.video, format: 'json'});
      const response = await fetch('https://www.youtube.com/oembed?' + args, {signal: AbortSignal.timeout(8000)});
      if (!response.ok) return json({title:''});
      const metadata = await response.json();
      return json({title:clean(metadata.title), channel:clean(metadata.author_name)});
    }
    if (route === 'lyrics') return json(await lyrics(input));
    if (route === 'alternatives') return json(await alternatives(input.query, current.video));
    if (route !== 'state') return json({error:'Unknown route'}, 404);
    const position = Math.round(Number(input.position)), duration = Math.round(Number(input.duration));
    if (![position,duration].every(v => Number.isSafeInteger(v) && v >= 0) || !['playing','paused','buffering','ended','error','waiting'].includes(input.state)) return json({error:'Invalid state'}, 400);
    const lrc = typeof input.lrc === 'string' ? input.lrc.slice(0, 100000) : '';
    const output = `1\t${current.key}\t${++sequence}\t${position}\t${duration}\t${input.state}\t${clean(input.title)}\n${lrc}`;
    await writeAtomic(stateFile, output);
    return json({ok:true});
  } catch (error) { return json({error: String(error.message || error)}, 400); }
});
server.listen(0, '127.0.0.1', () => {
  // 1.26.1: YouTube identifies the embedding page by its Referer. A named host (localhost)
  // is accepted where a bare IP address may not be; 127.0.0.1 still works too.
  const port = server.address().port;
  origin = `http://localhost:${port}`;
  origins = [origin, `http://127.0.0.1:${port}`];
  console.log(`Abre esta dirección en una ventana del navegador y déjala visible:\n${origin}/${token}\nDatos del mod: ${data}\nCtrl+C cierra el companion.`);
  if (process.platform === 'win32' && process.argv.includes('--open')) {
    const browser = spawn('explorer.exe', [origin + '/' + token], {detached:true, stdio:'ignore'});
    browser.on('error', () => console.log('Abre la dirección de arriba a mano.'));
    browser.unref();
  }
});
