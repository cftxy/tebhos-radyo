// Gerçek token olmadan botu dener: sahte HTTP API + Gateway. Kullanım: node test/sahte-tebhos.mjs
// Botun ortamı: TEBHOS_API=http://127.0.0.1:PORT, PLAYER_URL ve RESOLVER_URL=http://127.0.0.1:PORT+1
// DUGME=1: TEBHOS düğmeleri destekliyormuş gibi davranır.
import { createServer } from 'node:http';
import { createHash } from 'node:crypto';

const PORT = Number(process.env.PORT ?? 7190);
const BUTTONS = process.env.DUGME === '1';
const log = [];
const waiters = [];
const failures = [];
let socket;
let seq = 0;
let nextId = 100;
let limited = false;
let card; // güncel oynatıcı kartı; taşındıkça değişir
const note = (entry) => {
  log.push(entry);
  for (const w of [...waiters]) if (w.test(entry)) { waiters.splice(waiters.indexOf(w), 1); w.done(entry); }
};
const waitFor = (test, ms = 15000) => {
  const old = log.findIndex(test);
  if (old >= 0) return Promise.resolve(log.splice(0, old + 1).at(-1));
  return new Promise((done, fail) => {
    waiters.push({ test, done: (e) => { log.length = 0; done(e); } });
    setTimeout(() => fail(new Error('zaman aşımı')), ms);
  });
};

const server = createServer(async (req, res) => {
  let raw = '';
  for await (const c of req) raw += c;
  const json = (status, body) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(body)); };
  if (req.url === '/.well-known/tebhos') return json(200, { endpoints: { gateway: `ws://127.0.0.1:${PORT}` } });
  if (req.url === '/dosya.csv') { res.writeHead(200); return res.end('Track name,Artist name\nKuzu Kuzu,Tarkan\nSenden Daha Güzel,Duman\n'); }
  if (req.headers.authorization !== 'Bot sahte-token') return json(401, { code: 'UNAUTHORIZED' });
  if (!limited) { limited = true; return json(429, { code: 'RATE_LIMITED', retry_after: 0.3 }); }
  const form = req.headers['content-type']?.startsWith('multipart/');
  const body = form ? JSON.parse(raw.match(/name="payload_json"\r\n\r\n(.*)\r\n/)[1]) : raw ? JSON.parse(raw) : {};
  if (form) body.file = raw.match(/name="files\[0\]"; filename="([^"]*)"/)[1];
  if (req.method === 'GET' && req.url === '/v1/guilds/g') return json(200, { id: 'g', banner: 'afis' });
  if (req.method === 'GET' && req.url.startsWith('/v1/users/')) return json(200, { id: 'x', username: 'genel-' + req.url.split('/').pop(), avatar: null });
  if (req.method === 'GET' && req.url.includes('/members/')) {
    const user = req.url.split('/').pop();
    return user === 'yok' ? json(404, { code: 'UNKNOWN_MEMBER' }) : json(200, { nick: null, user: { id: user, username: 'ad-' + user, avatar: 'yuz' } });
  }
  const embed = body.embeds?.[0];
  const text = [body.content, embed?.title, embed?.description].filter(Boolean).join('\n');
  const id = req.url.match(/messages\/(\d+)/)?.[1] ?? String(nextId++);
  if (req.method === 'POST' && text.includes('Konum:')) card = id;
  note({ type: req.method, url: decodeURIComponent(req.url), id, text, body });
  json(200, { id, ...(BUTTONS && body.components ? { components: body.components } : {}) });
});

const send = (payload) => {
  const data = Buffer.from(JSON.stringify(payload));
  const head = data.length < 126 ? Buffer.from([0x81, data.length]) : Buffer.from([0x81, 126, data.length >> 8, data.length & 255]);
  socket.write(Buffer.concat([head, data]));
};
const event = (t, d) => send({ op: 0, t, d, s: ++seq });

server.on('upgrade', (req, s) => {
  socket = s;
  const accept = createHash('sha1').update(req.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
  s.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  s.on('error', () => {});
  let buf = Buffer.alloc(0);
  s.on('data', (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    while (buf.length >= 6) {
      let len = buf[1] & 127, at = 2;
      if (len === 126) { len = buf.readUInt16BE(2); at = 4; }
      if (buf.length < at + 4 + len) return;
      const mask = buf.subarray(at, at + 4);
      const data = Buffer.from(buf.subarray(at + 4, at + 4 + len)).map((b, i) => b ^ mask[i % 4]);
      const op = buf[0] & 15;
      buf = buf.subarray(at + 4 + len);
      if (op !== 1) continue;
      const p = JSON.parse(data);
      if (p.op === 1) send({ op: 11 });
      note({ type: 'ws', op: p.op, d: p.d });
    }
  });
  send({ op: 10, d: { heartbeat_interval: 2000 } });
});

// Sahte player ve resolver: gerçek ses ve YouTube olmadan kart akışı denenir.
const track = (n) => ({ title: `Şarkı ${n}`, url: `https://www.youtube.com/watch?v=${n}`, duration_secs: 200, uploader: 'Kanal', thumbnail: null, requested_by: '' });
let state = { current: null, position_secs: 0, paused: false, volume: 75, loop_mode: 'off', queue: [] };
let stopped = null; // durdurulan kuyruk
let feed;
let broken = false; // çizim servisi bozuk
let bridge = 'b2'; // etkin ses bağlantısı
const tell = (type, more = {}) => feed.write(JSON.stringify({ connection_id: bridge, guild_id: 'g', text_channel_id: 'yazi', kind: { type, ...more } }) + '\n');
createServer(async (req, res) => {
  let raw = '';
  for await (const c of req) raw += c;
  const json = (status, body) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(body)); };
  if (req.url === '/events') { feed = res; res.writeHead(200); return res.write('\n'); }
  if (req.method === 'DELETE' && req.url === '/sessions') state = { ...state, current: null, queue: [], position_secs: 0, loop_mode: 'off' };
  if (req.method === 'DELETE') return json(204, {});
  if (req.url === '/start') { note({ type: 'start', url: JSON.parse(raw).url }); return json(200, null); }
  if (req.url === '/list') { // ilk parça hemen, kalanı sonra gelir
    const all = Array.from({ length: 30 }, (_, i) => track(i + 100));
    res.writeHead(200); res.write(JSON.stringify(all.slice(0, 1)) + '\n');
    await pause(1000); note({ type: 'rest' });
    return res.end(JSON.stringify(all.slice(1)) + '\n');
  }
  if (req.url === '/about') return json(200, raw.includes('playlist') ? { url: 'liste-1', title: 'Yaz Listesi', image: null } : null);
  if (['/profile', '/top', '/ranking'].includes(req.url)) {
    note({ type: 'draw', url: req.url, body: JSON.parse(raw) });
    if (broken) return json(500, { kind: 'internal' });
    res.writeHead(200); return res.end('resim');
  }
  if (req.url === '/related') return json(200, [track(1), track(9)]);
  if (req.url === '/resolve' && raw.includes('playlist/uzun')) return json(200, Array.from({ length: 30 }, (_, i) => track(i + 100)));
  if (req.url === '/resolve' && raw.includes('spotify.com/playlist')) return json(404, { kind: 'not_found' });
  if (req.url === '/resolve' && raw.includes('spotify')) return json(400, { kind: 'unsupported' });
  if (req.url === '/resolve') { const { limit } = JSON.parse(raw); return json(200, Array.from({ length: limit }, (_, i) => track(i + 1))); }
  if (req.method === 'PUT') return JSON.parse(raw).endpoint.includes(':9') ? json(500, { kind: 'internal' }) : json(204, {});
  const { type, value } = JSON.parse(raw);
  note({ type: 'player', command: type, value });
  if (type === 'enqueue') {
    const all = [...value];
    if (!state.current) { state.current = all.shift(); tell('track_started', { track: state.current }); }
    state.queue.push(...all);
  }
  if (type === 'resume' && !state.current) {
    if (!stopped) return json(400, { kind: 'bad_request' });
    state = stopped; stopped = null;
  }
  if (type === 'enqueue_rest') state.queue.push(...value);
  if (type === 'pause' || type === 'resume') state.paused = type === 'pause';
  if (type === 'loop') state.loop_mode = value;
  if (type === 'sound') state.sound = value;
  if (type === 'stop' && state.current) stopped = state;
  if (type === 'stop') state = { ...state, current: null, queue: [] };
  if (type === 'skip_to' && value > state.queue.length) return json(400, { kind: 'bad_request' });
  if (type === 'seek' && value >= 200) return json(400, { kind: 'bad_request' });
  json(200, state);
}).listen(PORT + 1, '127.0.0.1');

const say = (content, user = 'u1', attachments = []) => event('MESSAGE_CREATE', {
  attachments,
  id: String(nextId++), channel_id: 'yazi', guild_id: 'g', content, author: { id: user }, member: { roles: [] } });
const pause = (ms) => new Promise((r) => setTimeout(r, ms));
const check = async (name, run) => {
  try { await run(); console.log('GEÇTİ ', name); } catch (e) { failures.push(name); console.log('KALDI ', name, '-', e.message); }
  await pause(1300); // komut bekleme süresi
};
const reply = (part, type = 'POST') => waitFor((e) => e.type === type && e.text?.includes(part));

server.listen(PORT, '127.0.0.1', async () => {
  await check('kimlik gönderilir', async () => {
    const e = await waitFor((x) => x.op === 2, 30000);
    if (e.d.token !== 'sahte-token') throw new Error('token yanlış');
  });
  event('READY', { session_id: 'oturum', user: { id: 'bot', username: 'deneme' }, guilds: [] });
  event('GUILD_CREATE', { id: 'g', properties: { owner_id: 'u1' }, roles: [{ id: 'g', permissions: '0' }], voice_states: [] });
  await pause(500);
  await check('durumda sunucu sayısı yazar', () => waitFor((x) => x.op === 3 && x.d.status === 'online' && x.d.custom_status.text === '1 sunucuda', 10000));
  await check('ping yanıtı (ilk istek 429 yer, tekrar dener)', () => { say('!ping'); return reply('Buradayım', 'PATCH'); });
  await check('yardım', () => { say('!yardım'); return reply('!çal'); });
  await check('yardım sayfaları okla çevrilir, başkası çeviremez', async () => {
    say('!yardım');
    const e = await reply('deneme · Komutlar');
    if (e.body.embeds[0].footer.text !== '1 / 7') throw new Error('sayfa sayısı yanlış');
    await waitFor((x) => x.type === 'PUT' && x.id === e.id && x.url.includes('▶'));
    const turn = (user) => event('MESSAGE_REACTION_ADD', { user_id: user, channel_id: 'yazi', message_id: e.id, guild_id: 'g', emoji: { name: 'muzik_chevron_right', id: '1' } });
    turn('u2');
    await pause(300);
    turn('u1');
    const p = await waitFor((x) => x.type === 'PATCH' && x.id === e.id);
    if (p.body.embeds[0].footer.text !== '2 / 7') throw new Error('yanlış sayfa: ' + p.body.embeds[0].footer.text);
  });
  await check('davet bağlantısını bot üretir', () => { say('!davet'); return reply('client_id=bot&scope=bot&permissions=3525696'); });
  await check('yönetim komutları', () => { say('!yardım yönetim'); return reply('Yönetim komutları'); });
  await check('etiketle komut', () => { say('<@bot> ping'); return reply('Buradayım', 'PATCH'); });
  await check('ses kanalında değilken çal', () => { say('!çal deneme'); return reply('Önce bir ses kanalına gir'); });
  await check('yetkisiz önek değiştiremez', () => { say('!önek ?', 'u2'); return reply('Sunucuyu Yönet'); });
  await check('önek değişir', async () => { say('!önek ?'); await reply('Yeni önek'); await pause(1300); say('?ping'); await reply('Buradayım', 'PATCH'); });
  event('VOICE_STATE_UPDATE', { guild_id: 'g', channel_id: 'ses', user_id: 'u1', connection_id: 'k1' });
  await check('ses kanalı doluysa anlaşılır hata', async () => {
    say('?katıl');
    const e = await waitFor((x) => x.op === 4);
    if (e.d.channel_id !== 'ses' || e.d.connection_id) throw new Error('katılma isteği yanlış');
    send({ op: 12, d: { code: 'VOICE_CHANNEL_FULL' } });
    await reply('Ses kanalına giremedim');
  });
  await check('player bağlanamazsa kanaldan çıkılır', async () => {
    say('?sestest');
    await waitFor((x) => x.op === 4);
    event('VOICE_SERVER_UPDATE', { token: 'x', endpoint: 'ws://127.0.0.1:9', connection_id: 'b1', channel_id: 'ses', guild_id: 'g' });
    const e = await waitFor((x) => x.op === 4 && x.d.channel_id === null, 25000);
    if (e.d.connection_id !== 'b1') throw new Error('yanlış bağlantı kapatıldı');
  });
  const press = (action, message, user = 'u1') => BUTTONS
    ? event('INTERACTION_CREATE', { id: '5', token: 'tk', guild_id: 'g', member: { user: { id: user }, roles: [] }, message: { id: message }, data: { custom_id: action } })
    : event('MESSAGE_REACTION_ADD', { user_id: user, channel_id: 'yazi', message_id: message, guild_id: 'g', emoji: { name: { toggle: '⏯', loop: 'muzik_repeat', stop: '⏹', save: 'muzik_star', sound: 'muzik_sliders' }[action] } });
  await check('çal: bekleme mesajı karta dönüşür', async () => {
    // İndirme, kanala girmeden başlar; ikisi ayrı yollardan geldiği için sıraları değişebilir.
    const both = Promise.all([waitFor((x) => x.type === 'start'), waitFor((x) => x.op === 4)]);
    say('?çal deneme');
    await both;
    event('VOICE_SERVER_UPDATE', { token: 'x', endpoint: 'ws://ses', connection_id: 'b2', channel_id: 'ses', guild_id: 'g' });
    const e = await reply('Çalıyor', 'PATCH');
    card = e.id;
    for (const part of ['Şarkı 1', 'YouTube · Kanal · 3:20', 'İsteyen: <@u1>', 'Konum: 0:00 · Kuyruk: 0 parça', 'Ses: 75', 'Ses kanalı: <#ses>'])
      if (!e.text.includes(part)) throw new Error('kartta yok: ' + part);
  });
  if (!BUTTONS) await check('düğme yoksa tepkiler eklenir', () => waitFor((x) => x.type === 'PUT' && x.id === card && x.url.includes('⏹')));
  await check('karttan duraklat ve devam', async () => {
    press('toggle', card);
    await reply('Duraklatıldı', 'PATCH');
    await pause(1300);
    press('toggle', card);
    await reply('Çalıyor', 'PATCH');
  });
  if (BUTTONS) await check('düğme onaylanır, dışarıdaki uyarılır', async () => {
    press('toggle', card, 'u9');
    const e = await waitFor((x) => x.url?.includes('/interactions/') && x.body.type === 4);
    if (!e.body.data.content.includes('aynı ses kanalında')) throw new Error('uyarı yanlış');
  });
  await check('karttan favorilere eklenir, ikincisi sessiz', async () => {
    press('save', card);
    await reply('favorilerine eklendi');
    await pause(1300);
    press('save', card);
    await pause(1300);
    if (log.some((x) => x.text?.includes('favorilerine'))) throw new Error('ikinci kez eklendi');
    say('?liste'); await reply('**favoriler** · 1 parça');
  });
  await check('karttan tekrar', () => { press('loop', card); return waitFor((x) => x.command === 'loop' && x.value === 'track'); });
  await check('karttan açılan ses paneli bası ve efekti değiştirir', async () => {
    await pause(1300);
    press('sound', card);
    const { id } = await reply('Bas: ▱▱▱▱▱');
    await waitFor((x) => x.type === 'PUT' && x.id === id && x.url.includes('❌'));
    const tap = (name, user = 'u1', type = 'ADD') => event('MESSAGE_REACTION_' + type, { user_id: user, channel_id: 'yazi', message_id: id, guild_id: 'g', emoji: { name } });
    const sent = async () => (await waitFor((x) => x.command === 'sound')).value;
    // Art arda iki basış iki kademe eder; tepkiyi geri almak da basmaktır.
    tap('muzik_bass_up'); tap('muzik_bass_up', 'u1', 'REMOVE');
    await sent(); if ((await sent()).bass !== 2) throw new Error('basış kayboldu');
    tap('🐢'); const now = await sent();
    if (now.effect !== 'slowed' || now.bass !== 2) throw new Error('efekt yanlış: ' + JSON.stringify(now));
    await pause(1300); log.length = 0; // karta basmak da komut bekleme süresine girer
    tap('muzik_effect_8d', 'yabancı'); await pause(300);
    if (log.some((x) => x.command === 'sound')) throw new Error('kanalda olmayan değiştirdi');
    say('?bass 5'); await reply('Ses ayarı: Bas 5 · Slowed'); await pause(1300);
    if (!log.some((x) => x.type === 'PATCH' && x.id === id && x.text.includes('▰▰▰▰▰'))) throw new Error('panel güncellenmedi');
    say('?bass 9'); await reply('0 ile 5 arasında'); await pause(1300);
    say('?efekt'); await reply('Slowed · açık'); await waitFor((x) => x.type === 'DELETE' && x.id === id); await pause(1300);
    say('?efekt kapat'); await reply('Efekt yok');
  });
  await check('açılamayan Spotify bağlantısı anlatılır', () => { say('?çal https://open.spotify.com/artist/x'); return reply('Bu Spotify bağlantısını açamadım', 'PATCH'); });
  await check('gizli Spotify listesi anlatılır', () => { say('?çal https://open.spotify.com/playlist/x?pt=1'); return reply('listesi gizli', 'PATCH'); });
  await check('ikinci şarkı kuyruğa eklenir', () => { say('?çal ikinci'); return reply('kuyruğa eklendi · sıra 1', 'PATCH'); });
  await check('altına mesaj birikince kart en alta taşınır', async () => {
    log.length = 0; // önceki adımlarda da taşınmış olabilir
    const old = card;
    for (const t of ['a', 'b', 'c', 'd']) say(t, 'u2');
    const e = await waitFor((x) => x.type === 'POST' && x.id !== old && x.text.includes('Konum:'));
    await waitFor((x) => x.type === 'DELETE' && x.id === old);
    if (!BUTTONS) await waitFor((x) => x.type === 'PUT' && x.id === e.id && x.url.includes('⏹'));
    if (card !== e.id) throw new Error('yeni kart izlenmiyor');
    press('toggle', card); await waitFor((x) => x.command === 'pause'); await pause(1300);
    press('toggle', card); await waitFor((x) => x.command === 'resume');
  });
  await check('şimdi: yeni kart açılır, eskisi silinir', async () => {
    const old = card;
    say('?şimdi');
    await waitFor((x) => x.type === 'DELETE' && x.id === old);
  });
  await check('ara ve numarayla seç', async () => {
    say('?ara deneme');
    await reply('Arama sonuçları');
    await pause(1300);
    say('3');
    const e = await waitFor((x) => x.command === 'enqueue');
    if (e.value[0].title !== 'Şarkı 3') throw new Error('yanlış parça seçildi');
  });
  await check('sıraya atla ve taşı', async () => {
    say('?atla 1'); await waitFor((x) => x.command === 'skip_to' && x.value === 1); await pause(1300);
    say('?atla 9'); await reply('Bu sırada parça yok'); await pause(1300);
    say('?taşı 2 1'); await waitFor((x) => x.command === 'move' && x.value[0] === 2 && x.value[1] === 1); await pause(1300);
    say('?taşı 2'); await reply('İki sıra numarası');
  });
  await check('bir kez tekrar', () => { say('?tekrar birkez'); return waitFor((x) => x.command === 'loop' && x.value === 'once'); });
  await check('kısma: bot dinlemeye geçer, kapanınca sağırlaşır', async () => {
    // Gateway mesajı ve player komutu ayrı yollardan gelir, sıraları değişebilir.
    const both = (on) => Promise.all([waitFor((x) => x.op === 4), waitFor((x) => x.command === 'duck' && x.value === on)]);
    const opened = both(true); say('?kısma aç');
    if ((await opened)[0].d.self_deaf) throw new Error('bot hâlâ sağır');
    await pause(1300);
    const closed = both(false); say('?kısma kapat');
    if (!(await closed)[0].d.self_deaf) throw new Error('bot dinlemeyi bırakmadı');
  });
  await check('kuyruk', () => { say('?kuyruk'); return reply('2. [Şarkı 3]'); });
  await check('sar', async () => { say('?sar 1:30'); await reply('1:30 konumuna'); await pause(1300); say('?sar 9:00'); await reply('dışında'); });
  await check('liste kaydet, göster, sil', async () => {
    say('?liste kaydet Yol'); await reply('3 parça'); await pause(1300);
    say('?liste'); await reply('**yol** · 3 parça'); await pause(1300);
    say('?liste sil yol'); await reply('Liste silindi');
  });
  await check('adsız liste: sıradaki boş ad verilir, silmek ad ister', async () => {
    say('?liste oluştur'); await reply('**liste 1** oluşturuldu'); await pause(1300);
    say('?liste kaydet'); await reply('**liste 2**'); await pause(1300);
    say('?liste sil'); await reply('Hangi liste?'); await pause(1300);
    say('?liste oluştur liste 1'); await reply('zaten var');
  });
  await check('dosyadan bütün liste aktarılır', async () => {
    say('?liste aktar yol'); await reply('dosya olarak ekleyip'); await pause(1300);
    say('?liste aktar yol', 'u1', [{ url: 'https://evil.com/a.csv', size: 9 }]); await reply('indiremedim'); await pause(1300);
    say('?liste aktar yol', 'u1', [{ url: `http://127.0.0.1:${PORT}/dosya.csv`, size: 90 }]); await reply('2 şarkı aktarıldı'); await pause(1300);
    say('?liste göster yol'); await reply('Tarkan - Kuzu Kuzu'); await pause(1300);
    say('?çal', 'u1', [{ url: `http://127.0.0.1:${PORT}/dosya.csv`, size: 90 }]);
    if ((await waitFor((x) => x.command === 'enqueue')).value.length !== 2) throw new Error('dosya çalınmadı');
  });
  await check('geçmiş', () => { say('?geçmiş'); return reply('Son çalınanlar'); });
  await check('dinleme sayılır, profil ve top kartı gönderilir', async () => {
    const drawn = async (path) => (await waitFor((x) => x.type === 'draw' && x.url === path)).body;
    say('?profil', 'u9'); await reply('Henüz dinleme kaydı yok'); await pause(1300);
    state = { ...state, current: { ...track(1), duration_secs: 20, requested_by: 'u1' }, position_secs: 100, paused: false };
    await pause(21000);
    say('?liste çal yol'); await waitFor((x) => x.command === 'enqueue'); await pause(1300);
    const sent = waitFor((x) => x.body?.file === 'profil.jpg');
    say('?profil <@u1>', 'u9');
    const { body } = await sent;
    if (body.attachments[0].id !== 0 || body.message_reference === undefined) throw new Error('resim yanlış gönderildi');
    await pause(1300);
    say('?profil'); const p = await drawn('/profile');
    if (p.name !== 'ad-u1' || !p.background.endsWith('/banners/g/afis.webp?size=1024') || !p.avatar.includes('/avatars/u1/yuz')) throw new Error('kart bilgisi yanlış: ' + JSON.stringify(p));
    const value = (icon) => p.stats.find((s) => s.icon === icon).value;
    if (Number(value('headphones')) < 1 || Number(value('disc')) < 1 || value('trophy') !== '1.' || value('streak') !== '1 gün') throw new Error('sayılar yanlış: ' + JSON.stringify(p.stats));
    await pause(1300);
    say('?top'); const t = await drawn('/top');
    if (t.rows[0][0].icon !== 'song' || !t.rows.flat().some((i) => i.icon === 'list' && i.title === 'yol')) throw new Error('satırlar yanlış: ' + JSON.stringify(t.rows));
    await waitFor((x) => x.body?.file === 'top.jpg' && x.text.includes('en çok dinledikleri')); await pause(1300);
    broken = true; say('?top sunucu hafta'); await reply('Sunucunun en çok dinledikleri · son 7 gün\n\n**Şarkı 1**'); broken = false; await pause(1300);
    say('?top çal'); if ((await waitFor((x) => x.command === 'enqueue')).value[0].title !== 'Şarkı 1') throw new Error('yanlış şarkı');
  });
  await check('sıralama tepkiyle sunucu ve global arasında değişir, gizlenen görünmez', async () => {
    const drawn = async () => (await waitFor((x) => x.type === 'draw' && x.url === '/ranking')).body;
    say('?sıralama');
    const here = await drawn();
    if (here.icon !== 'house' || here.people[0].name !== 'ad-u1' || !here.people[0].me) throw new Error('sunucu sırası yanlış: ' + JSON.stringify(here));
    const { id } = await waitFor((x) => x.type === 'POST' && x.body?.file === 'siralama.jpg');
    await waitFor((x) => x.type === 'PUT' && x.id === id && x.url.includes('🌍'));
    const tap = (emoji, user = 'u1') => event('MESSAGE_REACTION_ADD', { user_id: user, channel_id: 'yazi', message_id: id, guild_id: 'g', emoji: { name: emoji } });
    tap('🌍', 'u2'); await pause(300);
    if (log.some((x) => x.type === 'draw')) throw new Error('başkası değiştirdi');
    tap('🌍'); const all = await drawn();
    if (all.icon !== 'globe' || all.people[0].name !== 'genel-u1') throw new Error('global yanlış: ' + JSON.stringify(all));
    await waitFor((x) => x.type === 'PATCH' && x.id === id && x.body.file === 'siralama.jpg');
    tap('muzik_house'); if ((await drawn()).icon !== 'house') throw new Error('geri dönmedi');
    await pause(1300);
    say('?gizli aç'); await reply('Gizli dinleyici'); await pause(1300);
    say('?sıralama global'); if ((await drawn()).people[0].name !== 'Gizli dinleyici') throw new Error('gizlenen göründü'); await pause(1300);
    say('?gizli kapat'); await reply('yeniden görünür');
  });
  await check('müzik kanalı', async () => {
    say('?müzik-kanalı ayarla <#55>'); await reply('Müzik kanalı: <#55>'); await pause(1300);
    say('?müzik-kanalı'); await reply('Müzik kanalı: <#yazi>'); await pause(1300);
    say('düz yazı'); await waitFor((x) => x.command === 'enqueue');
  });
  await check('otoçal kuyruk bitince benzerini ekler', async () => {
    say('?otoçal aç'); await reply('Otomatik çalma açık'); await pause(500);
    const last = state.current; state = { ...state, current: null, queue: [] };
    tell('queue_ended', { last });
    const e = await waitFor((x) => x.command === 'enqueue');
    if (e.value.length !== 1 || e.value[0].title !== 'Şarkı 9') throw new Error('yakında çalınan tekrar seçildi');
    await waitFor((x) => (x.type === 'PATCH' || x.type === 'POST') && x.text?.includes('Otomatik çalma'));
  });
  await check('30 şarkılık Spotify listesinde sınır söylenir', () => { say('?çal https://open.spotify.com/playlist/uzun'); return waitFor((x) => x.type === 'PATCH' && x.text.includes('30 parça') && x.text.includes('CSV veya TXT')); });
  await check('karttan durdur', () => { press('stop', card); return reply('Kuyruk boş', 'PATCH'); });
  await check('boşken Spotify listesi: ilk şarkı kalanı beklemeden çalar', async () => {
    say('?çal https://open.spotify.com/playlist/uzun');
    const first = await waitFor((x) => x.command === 'enqueue' || x.type === 'rest');
    if (first.value?.length !== 1) throw new Error('listenin tamamı beklendi');
    if ((await waitFor((x) => x.command === 'enqueue_rest')).value.length !== 29) throw new Error('kalanı eksik');
    card = (await waitFor((x) => x.type === 'PATCH' && x.text.includes('30 parça'))).id;
    await pause(1300);
    press('stop', card); await reply('Kuyruk boş', 'PATCH');
  });
  await check('durdurunca devam geri getirir, boşken söylenir', async () => {
    say('?devam'); await reply('Devam ediyor'); await pause(1300);
    say('?durdur'); await reply('Durduruldu. Kaldığı yerden'); await pause(1300);
    say('r!devam'); await reply('Devam ediyor'); await pause(1300);
    say('R?durdur'); await reply('Durduruldu'); stopped = null; await pause(1300);
    say('?devam'); await reply('Devam edecek parça yok');
  });
  await check('DJ olmayan yalnızca kendi eklediğini atlar ve siler', async () => {
    event('GUILD_ROLE_CREATE', { guild_id: 'g', role: { id: '77', permissions: '0' } });
    event('VOICE_STATE_UPDATE', { guild_id: 'g', channel_id: 'ses', user_id: 'u2', connection_id: 'k2' });
    await pause(300);
    say('?dj <@&77>'); await reply('DJ rolü: <@&77>'); await pause(1300);
    const of = (n, user) => ({ ...track(n), requested_by: user });
    state = { ...state, current: of(1, 'u1'), queue: [of(2, 'u2'), of(3, 'u1')] };
    say('?atla', 'u2'); await reply('DJ rolü gerekiyor'); await pause(1300);
    say('?sil 2', 'u2'); await reply('DJ rolü gerekiyor'); await pause(1300);
    say('?sil 1', 'u2'); await waitFor((x) => x.command === 'remove' && x.value === 1); await pause(1300);
    state.current = of(2, 'u2');
    say('?atla 1', 'u2'); await reply('DJ rolü gerekiyor'); await pause(1300);
    say('?durdur', 'u2'); await reply('DJ rolü gerekiyor'); await pause(1300);
    say('?atla', 'u2'); await waitFor((x) => x.command === 'skip'); await pause(1300);
    say('?dj kapat'); await reply('DJ rolü kapatıldı');
  });
  await check('kopunca oturum sürdürülür', async () => {
    socket.destroy();
    const e = await waitFor((x) => x.op === 6 || x.op === 2, 10000);
    if (e.op !== 6 || e.d.session_id !== 'oturum') throw new Error('Resume yerine Identify geldi');
  });
  await check('oturum düşünce müzik kaldığı yerden sürer', async () => {
    event('RESUMED', {});
    state = { ...state, current: track(5), queue: [track(6)], position_secs: 42, loop_mode: 'queue' };
    const before = card;
    send({ op: 9, d: false });
    await waitFor((x) => x.op === 2, 20000);
    // Bot altta kalan kartı bu arada kanalın sonuna taşımış olabilir; sürdürülen, son karttır.
    const old = card;
    console.log(`not: kart önce ${before}, oturum düşünce ${old}`);
    event('READY', { session_id: 'yeni', user: { id: 'bot', username: 'deneme' }, guilds: [] });
    event('GUILD_CREATE', { id: 'g', properties: { owner_id: 'u1' }, roles: [], voice_states: [{ user_id: 'u1', connection_id: 'k1', channel_id: 'ses' }] });
    await waitFor((x) => x.op === 4 && x.d.channel_id === 'ses');
    bridge = 'b3';
    event('VOICE_SERVER_UPDATE', { token: 'x', endpoint: 'ws://ses', connection_id: 'b3', channel_id: 'ses', guild_id: 'g' });
    if ((await waitFor((x) => x.command === 'enqueue')).value[0].title !== 'Şarkı 5') throw new Error('yanlış parça');
    if ((await waitFor((x) => x.command === 'enqueue')).value[0].title !== 'Şarkı 6') throw new Error('kuyruk gelmedi');
    await waitFor((x) => x.command === 'loop' && x.value === 'queue');
    await waitFor((x) => x.command === 'seek' && x.value === 42);
    await waitFor((x) => x.type === 'PATCH' && x.id === old && x.text.includes('Şarkı 5'));
  });
  console.log(failures.length ? `${failures.length} deneme kaldı` : 'hepsi geçti');
  process.exit(failures.length ? 1 : 0);
});
