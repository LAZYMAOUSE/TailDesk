// TailDesk 客戶端（網頁版 + iOS App 共用）
// 協定說明見 crates/proto/src/lib.rs
'use strict';

const $ = (s) => document.querySelector(s);
const DEFAULT_PORT = 47300;
const bridge = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.taildesk;
const IS_APP = !!bridge || location.protocol === 'file:' || new URLSearchParams(location.search).has('app');
const IS_TOUCH = 'ontouchstart' in window || navigator.maxTouchPoints > 0;

function native(cmd, arg) {
  try { if (bridge) bridge.postMessage({ cmd, arg }); } catch (_) { /* ignore */ }
}

// 資料保存：iOS App 內存到 UserDefaults（由原生端注入 window.__tdStore），網頁版用 localStorage
const store = {
  get(k) {
    if (bridge && window.__tdStore) return k in window.__tdStore ? window.__tdStore[k] : null;
    try { return localStorage.getItem(k); } catch (_) { return null; }
  },
  set(k, v) {
    if (bridge) { (window.__tdStore = window.__tdStore || {})[k] = v; native('store', { key: k, value: v }); }
    try { localStorage.setItem(k, v); } catch (_) {}
  },
  remove(k) {
    if (bridge) { if (window.__tdStore) delete window.__tdStore[k]; native('store', { key: k, value: null }); }
    try { localStorage.removeItem(k); } catch (_) {}
  },
};

// ───────────────────────── 狀態 ─────────────────────────
const prefs = Object.assign({
  mouseMode: IS_TOUCH ? 'trackpad' : 'direct', // trackpad | direct
  pinchMode: 'scroll',                          // scroll | zoom
  imeKey: 'ShiftRight',                         // 鍵盤「中/英」鍵送出的按鍵
  speed: 1.6,
  scrollSpeed: 1.0,
  natural: true,
  quality: 60,
  fps: 30,
}, JSON.parse(store.get('td.prefs') || '{}'));
const savePrefs = () => store.set('td.prefs', JSON.stringify(prefs));

const S = {
  ws: null, authed: false, manualClose: false, everAuthed: false,
  target: null,            // { addr, pw }
  retry: 0, retryTimer: 0,
  w: 0, h: 0,
  scale: 1, ox: 0, oy: 0, fitScale: 1, userZoomed: false,
  cx: 0, cy: 0, localCursorUntil: 0,
  mods: new Set(),         // 特殊鍵面板上鎖定的修飾鍵
  kbdOpen: false,
};

const stage = $('#stage');
const canvas = $('#screen');
const ctx = canvas.getContext('2d', { alpha: false });
const cursorEl = $('#cursor');
const kb = $('#kbInput');

// ───────────────────────── 連線 ─────────────────────────
function normalizeAddr(addr) {
  addr = addr.trim().replace(/^(https?|wss?):\/\//, '').replace(/\/.*$/, '');
  if (!addr) return addr;
  if (addr.startsWith('[')) return addr.includes(']:') ? addr : `${addr}:${DEFAULT_PORT}`;
  const colons = (addr.match(/:/g) || []).length;
  if (colons === 0) return `${addr}:${DEFAULT_PORT}`;
  if (colons > 1) return `[${addr}]:${DEFAULT_PORT}`; // 裸 IPv6
  return addr;
}

function connect(target) {
  clearTimeout(S.retryTimer);
  S.target = target;
  S.manualClose = false;
  if (S.ws) { S.ws.onclose = null; try { S.ws.close(); } catch (_) {} }
  setStatus('連線中…');
  const secure = location.protocol === 'https:';
  let ws;
  try {
    ws = new WebSocket(`${secure ? 'wss' : 'ws'}://${normalizeAddr(target.addr)}/ws`);
  } catch (e) {
    loginError('位址格式錯誤');
    return;
  }
  ws.binaryType = 'arraybuffer';
  S.ws = ws;
  ws.onopen = async () => {
    // 能解 H.264（iOS 16.4 以上）就跟主機說；舊版主機會忽略，照樣送 JPEG
    const auth = { t: 'auth', password: target.pw };
    if (await canH264()) auth.codecs = ['h264'];
    resetH264();
    if (ws.readyState === 1) ws.send(JSON.stringify(auth));
  };
  ws.onmessage = (ev) => {
    S.lastMsg = performance.now();
    if (typeof ev.data === 'string') onHostMsg(JSON.parse(ev.data));
    else onFrame(ev.data);
  };
  ws.onclose = () => {
    const wasAuthed = S.authed;
    S.authed = false;
    S.ws = null;
    native('idle', false);
    if (S.manualClose) return;
    if (wasAuthed || (S.everAuthed && S.retry > 0)) {
      // 連線中斷：自動重連
      const delay = Math.min(1000 * 2 ** S.retry, 10000);
      S.retry++;
      setStatus(`連線中斷，${Math.round(delay / 1000)} 秒後重新連線…`);
      S.retryTimer = setTimeout(() => connect(S.target), delay);
    } else if (!S.loginFailed) {
      loginError('無法連線到主機，請確認 Tailscale 已連線、Host 程式已啟動');
    }
    S.loginFailed = false;
  };
}

function send(obj) {
  if (S.ws && S.ws.readyState === 1 && S.authed) S.ws.send(JSON.stringify(obj));
}

function disconnect() {
  S.manualClose = true;
  clearTimeout(S.retryTimer);
  send({ t: 'release_all' });
  if (S.ws) S.ws.close();
  S.authed = false;
  S.everAuthed = false;
  S.wantMonitor = false;
  closeKeyboard();
  VK.close();
  showUI(false);
  setStatus(null);
  showLogin();
}

function onHostMsg(m) {
  switch (m.t) {
    case 'hello':
      break;
    case 'auth_ok':
      S.authed = true;
      S.everAuthed = true;
      S.retry = 0;
      setStatus(null);
      setSize(m.w, m.h);
      $('#login').hidden = true;
      showUI(true);
      send({ t: 'config', quality: prefs.quality, fps: prefs.fps });
      if (document.hidden) send({ t: 'visibility', hidden: true });
      native('idle', true);
      if (S.wantMonitor && S.monitor != null) send({ t: 'select_monitor', index: S.monitor });
      rememberTarget();
      onAuthOk && onAuthOk();
      break;
    case 'auth_fail':
      S.loginFailed = true;
      S.manualClose = true;
      S.everAuthed = false;
      setStatus(null);
      showUI(false);
      loginError(m.msg || '驗證失敗');
      if (IS_APP && S.target && S.target.id) {
        // App：直接打開這台主機的密碼欄，改好按「儲存並連線」
        const h = loadHosts().find((x) => x.id === S.target.id);
        if (h) editHost(h, true);
      }
      break;
    case 'size':
      setSize(m.w, m.h);
      break;
    case 'cursor':
      setCursorShape(m);
      break;
    case 'monitors':
      S.monitors = m.list.length;
      S.monitor = m.current;
      updateScreenBtn();
      break;
    case 'error':
      toast(m.msg);
      break;
  }
}
let onAuthOk = null;

// 連線成功：App 模式把密碼存回主機清單，並記住「上次連線的主機」供下次自動連線
function rememberTarget() {
  if (!IS_APP || !S.target || !S.target.id) return;
  const hosts = loadHosts();
  const h = hosts.find((x) => x.id === S.target.id);
  if (h && h.pw !== S.target.pw) { h.pw = S.target.pw; saveHosts(hosts); }
  store.set('td.last', S.target.id);
}

// 多螢幕：依序切換 螢幕 1 → 2 → … → 全部
function updateScreenBtn() {
  const b = $('#btnScreen');
  b.hidden = !(S.monitors > 1);
  b.textContent = S.monitor < 0 ? '🖵 全部' : `🖵 ${S.monitor + 1}`;
}

// ───────────────────────── 畫面 ─────────────────────────
let renderChain = Promise.resolve();

function onFrame(buf) {
  renderChain = renderChain
    .then(() => (new Uint8Array(buf, 0, 1)[0] === 3 ? drawH264(buf) : drawFrame(buf)))
    .catch((e) => console.error('frame', e))
    .then(() => send({ t: 'ack' }));
}

function decodeJpeg(bytes) {
  const blob = new Blob([bytes], { type: 'image/jpeg' });
  if (window.createImageBitmap) {
    return createImageBitmap(blob).catch(() => decodeViaImg(blob));
  }
  return decodeViaImg(blob);
}

function decodeViaImg(blob) {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(blob);
    const img = new Image();
    img.onload = () => { URL.revokeObjectURL(url); resolve(img); };
    img.onerror = (e) => { URL.revokeObjectURL(url); reject(e); };
    img.src = url;
  });
}

// ───────────────────────── H.264（WebCodecs） ─────────────────────────
let h264Check = null;
function canH264() {
  if (!h264Check) {
    h264Check = (async () => {
      try {
        if (typeof VideoDecoder === 'undefined' || typeof EncodedVideoChunk === 'undefined') return false;
        const r = await VideoDecoder.isConfigSupported({ codec: 'avc1.640033', optimizeForLatency: true });
        return r.supported === true;
      } catch (_) {
        return false;
      }
    })();
  }
  return h264Check;
}
canH264();

const H = { dec: null, codec: '', ts: 0, waiting: [], asked: 0 };

// 請主機重送關鍵幀（半秒內只要一次）
function askKeyFrame() {
  if (performance.now() - H.asked < 500) return;
  H.asked = performance.now();
  send({ t: 'refresh' });
}

function resetH264() {
  if (H.dec) { try { H.dec.close(); } catch (_) {} }
  H.dec = null;
  H.codec = '';
  for (const done of H.waiting.splice(0)) done();
}

// 從 SPS 讀出 WebCodecs 要的編碼字串（例如 avc1.640033）
function avcCodec(data) {
  for (let i = 0; i + 7 < data.length; i++) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1 && (data[i + 3] & 0x1f) === 7) {
      const hex = (b) => b.toString(16).padStart(2, '0');
      return 'avc1.' + hex(data[i + 4]) + hex(data[i + 5]) + hex(data[i + 6]);
    }
  }
  return null;
}

function newDecoder(codec) {
  const dec = new VideoDecoder({
    output: (frame) => {
      // 編碼時寬高補成偶數，多出來的部分超出畫布會自動被裁掉
      ctx.drawImage(frame, 0, 0);
      frame.close();
      const done = H.waiting.shift();
      if (done) done();
    },
    error: (e) => {
      console.error('h264', e);
      resetH264();
      askKeyFrame();
    },
  });
  dec.configure({ codec, optimizeForLatency: true });
  return dec;
}

function drawH264(buf) {
  const dv = new DataView(buf);
  const cx = dv.getInt32(1, true);
  const cy = dv.getInt32(5, true);
  const key = (dv.getUint8(13) & 1) === 1;
  const data = new Uint8Array(buf, 14);
  if (performance.now() > S.localCursorUntil) {
    S.cx = cx;
    S.cy = cy;
    drawCursor();
  }
  if (data.length === 0) return;
  if (key) {
    const codec = avcCodec(data);
    if (codec && (!H.dec || codec !== H.codec)) {
      resetH264();
      try {
        H.dec = newDecoder(codec);
        H.codec = codec;
      } catch (e) {
        console.error('h264 configure', e);
        H.dec = null;
      }
    }
  }
  if (!H.dec || H.dec.state !== 'configured') {
    askKeyFrame(); // 還沒有關鍵幀可以開始解
    return;
  }
  // 等這張畫完才回 ack（和 JPEG 一樣），最多等 1 秒免得卡住
  return new Promise((resolve) => {
    let finished = false;
    const done = () => { if (!finished) { finished = true; resolve(); } };
    H.waiting.push(done);
    setTimeout(done, 1000);
    try {
      H.dec.decode(new EncodedVideoChunk({ type: key ? 'key' : 'delta', timestamp: H.ts++ * 33333, data }));
    } catch (e) {
      console.error('h264 decode', e);
      resetH264();
      askKeyFrame();
    }
  });
}

async function drawFrame(buf) {
  const dv = new DataView(buf);
  if (dv.getUint8(0) !== 1) return;
  const cx = dv.getInt32(1, true);
  const cy = dv.getInt32(5, true);
  const n = dv.getUint16(9, true);
  let p = 11;
  const jobs = [];
  for (let i = 0; i < n; i++) {
    const x = dv.getUint16(p, true);
    const y = dv.getUint16(p + 2, true);
    const len = dv.getUint32(p + 8, true);
    p += 12;
    const bytes = new Uint8Array(buf, p, len);
    p += len;
    jobs.push(decodeJpeg(bytes).then((img) => ({ x, y, img })));
  }
  const imgs = await Promise.all(jobs);
  for (const { x, y, img } of imgs) {
    ctx.drawImage(img, x, y);
    if (img.close) img.close();
  }
  if (performance.now() > S.localCursorUntil) {
    S.cx = cx;
    S.cy = cy;
    drawCursor();
  }
}

function setSize(w, h) {
  if (w === S.w && h === S.h) return;
  S.w = w; S.h = h;
  canvas.width = w;
  canvas.height = h;
  canvas.style.width = w + 'px';
  canvas.style.height = h + 'px';
  ctx.fillStyle = '#000';
  ctx.fillRect(0, 0, w, h);
  S.cx = w / 2; S.cy = h / 2;
  fit();
}

// ───────────────────────── 檢視（縮放 / 平移） ─────────────────────────
function viewport() {
  const vv = window.visualViewport;
  const kbh = S.vkOpen ? $('#vkbd').offsetHeight : 0; // 自訂鍵盤蓋住的高度
  return { w: vv ? vv.width : innerWidth, h: (vv ? vv.height : innerHeight) - kbh };
}

function fit() {
  if (!S.w) return;
  const vv = window.visualViewport; // 以整個螢幕計算縮放（自訂鍵盤打開時只平移、不縮小）
  const v = { w: vv ? vv.width : innerWidth, h: vv ? vv.height : innerHeight };
  S.fitScale = Math.min(v.w / S.w, v.h / S.h);
  S.scale = S.fitScale;
  S.userZoomed = false;
  clampView();
  applyView();
}

function clampView() {
  const v = viewport();
  const sw = S.w * S.scale, sh = S.h * S.scale;
  S.ox = sw <= v.w ? (v.w - sw) / 2 : Math.min(0, Math.max(v.w - sw, S.ox));
  S.oy = sh <= v.h ? (v.h - sh) / 2 : Math.min(0, Math.max(v.h - sh, S.oy));
}

function applyView() {
  canvas.style.transform = `translate(${S.ox}px,${S.oy}px) scale(${S.scale})`;
  // 放大到接近原尺寸以上時用銳利縮放，比較好讀字
  canvas.style.imageRendering = S.scale >= 1.5 ? 'pixelated' : 'auto';
  drawCursor();
}

function drawCursor() {
  const o = S.curOff || { x: 0, y: 0 };
  cursorEl.style.transform = `translate(${S.ox + S.cx * S.scale - o.x}px,${S.oy + S.cy * S.scale - o.y}px)`;
}

// 顯示電腦真正的游標圖案（I 形、手指、自訂游標…）；收不到時用內建箭頭
const cursorCache = new Map();
const CURSOR_PX = 32; // 一般 100% 縮放的游標格子大小；高 DPI 的大游標縮到這個大小
function setCursorShape(m) {
  const svg = cursorEl.querySelector('svg');
  let img = cursorEl.querySelector('img');
  if (m.id === 0) { cursorEl.style.visibility = 'hidden'; return; } // 電腦隱藏了游標
  cursorEl.style.visibility = '';
  if (m.data && !cursorCache.has(m.id)) {
    const bin = atob(m.data);
    const px = new Uint8ClampedArray(bin.length);
    for (let i = 0; i < bin.length; i++) px[i] = bin.charCodeAt(i);
    const cv = document.createElement('canvas');
    cv.width = m.w; cv.height = m.h;
    cv.getContext('2d').putImageData(new ImageData(px, m.w, m.h), 0, 0);
    cursorCache.set(m.id, { url: cv.toDataURL(), w: m.w, h: m.h, hx: m.hx, hy: m.hy });
  }
  const c = cursorCache.get(m.id);
  if (!c) { if (img) img.hidden = true; svg.style.display = ''; S.curOff = null; drawCursor(); return; }
  if (!img) { img = document.createElement('img'); img.alt = ''; cursorEl.appendChild(img); }
  const k = Math.min(1, CURSOR_PX / Math.max(c.w, c.h));
  img.src = c.url;
  img.style.width = c.w * k + 'px';
  img.style.height = c.h * k + 'px';
  img.hidden = false;
  svg.style.display = 'none';
  S.curOff = { x: c.hx * k, y: c.hy * k };
  drawCursor();
}

function toRemote(clientX, clientY) {
  return { x: (clientX - S.ox) / S.scale, y: (clientY - S.oy) / S.scale };
}

/** 觸控板模式下畫面放大時，讓游標保持在可見範圍內 */
function ensureCursorVisible() {
  const v = viewport();
  const m = 60;
  const sx = S.ox + S.cx * S.scale, sy = S.oy + S.cy * S.scale;
  let moved = false;
  if (S.w * S.scale > v.w) {
    if (sx < m) { S.ox += m - sx; moved = true; }
    else if (sx > v.w - m) { S.ox -= sx - (v.w - m); moved = true; }
  }
  if (S.h * S.scale > v.h) {
    if (sy < m) { S.oy += m - sy; moved = true; }
    else if (sy > v.h - m) { S.oy -= sy - (v.h - m); moved = true; }
  }
  if (moved) { clampView(); applyView(); }
}

function onViewportChange() {
  if (!S.w) return;
  if (!S.userZoomed && !S.kbdOpen) fit();
  else { clampView(); applyView(); }
  if (S.kbdOpen || S.vkOpen) ensureCursorVisible();
  placeFab();
}
window.addEventListener('resize', onViewportChange);
if (window.visualViewport) window.visualViewport.addEventListener('resize', onViewportChange);

// ───────────────────────── 輸入送出 ─────────────────────────
let pendingMove = null;
let wheelX = 0, wheelY = 0;
let flushScheduled = false;

function scheduleFlush() {
  if (!flushScheduled) { flushScheduled = true; requestAnimationFrame(flushInput); }
}

function flushInput() {
  flushScheduled = false;
  if (pendingMove) {
    send({ t: 'move', x: pendingMove.x, y: pendingMove.y });
    pendingMove = null;
  }
  const iy = Math.trunc(wheelY), ix = Math.trunc(wheelX);
  if (iy || ix) {
    send({ t: 'wheel', dx: ix, dy: iy });
    wheelY -= iy; wheelX -= ix;
  }
}

function moveTo(x, y) {
  S.cx = Math.max(0, Math.min(S.w - 1, x));
  S.cy = Math.max(0, Math.min(S.h - 1, y));
  S.localCursorUntil = performance.now() + 500;
  drawCursor();
  pendingMove = { x: Math.round(S.cx), y: Math.round(S.cy) };
  scheduleFlush();
}

function button(b, down) {
  flushInput();
  send({ t: 'button', b, down });
}

function click(b = 0) {
  button(b, true);
  button(b, false);
}

function addWheel(dx, dy) {
  wheelX += dx; wheelY += dy;
  scheduleFlush();
}

function keyEvent(code, down) {
  flushInput();
  send({ t: 'key', code, down });
}

/** 按一下某鍵（會套用特殊鍵面板上鎖定的修飾鍵） */
function tapKey(code) {
  const mods = [...S.mods];
  mods.forEach((m) => keyEvent(m, true));
  keyEvent(code, true);
  keyEvent(code, false);
  mods.reverse().forEach((m) => keyEvent(m, false));
  clearMods();
}

function combo(codes) {
  codes.forEach((c) => keyEvent(c, true));
  [...codes].reverse().forEach((c) => keyEvent(c, false));
  clearMods();
}

function charToCode(ch) {
  if (/^[a-z]$/i.test(ch)) return 'Key' + ch.toUpperCase();
  if (/^[0-9]$/.test(ch)) return 'Digit' + ch;
  const map = { ' ': 'Space', '-': 'Minus', '=': 'Equal', '[': 'BracketLeft', ']': 'BracketRight', ';': 'Semicolon',
    "'": 'Quote', ',': 'Comma', '.': 'Period', '/': 'Slash', '\\': 'Backslash', '`': 'Backquote' };
  return map[ch];
}

function typeText(s) {
  if (!s) return;
  if (S.mods.size && [...s].length === 1) {
    const code = charToCode(s);
    if (code) { tapKey(code); return; }
  }
  flushInput();
  send({ t: 'text', s });
  clearMods();
}

function clearMods() {
  if (!S.mods.size) return;
  S.mods.clear();
  document.querySelectorAll('[data-mod]').forEach((b) => b.classList.remove('latched'));
}

// ───────────────────────── 觸控手勢 ─────────────────────────
const LONG_PRESS_MS = 450;
const TAP_MS = 280;
const MOVE_THRESHOLD = 9;

const T = {
  mode: 'none',     // none | one | two | three | ignore
  start: null, last: null, startTime: 0, moved: false,
  longTimer: 0, downTimer: 0, longArmed: false, dragging: false,
  d0: 0, dLast: 0, c0: null, cLast: null, scale0: 1, ox0: 0, oy0: 0,
  maxTouches: 0,
  lastTap: null,    // { time, x, y, rx, ry } 用於雙擊對齊
};

const dist = (a, b) => Math.hypot(a.clientX - b.clientX, a.clientY - b.clientY);
const mid = (a, b) => ({ x: (a.clientX + b.clientX) / 2, y: (a.clientY + b.clientY) / 2 });

function ripple(x, y) {
  const r = $('#ripple');
  r.style.left = x + 'px';
  r.style.top = y + 'px';
  r.classList.remove('on');
  void r.offsetWidth;
  r.classList.add('on');
}

function onTouchStart(e) {
  e.preventDefault();
  if (!S.authed) return;
  const n = e.touches.length;
  T.maxTouches = Math.max(T.maxTouches, n);
  if (T.mode === 'ignore') return;

  if (n === 1) {
    const t = e.touches[0];
    T.mode = 'one';
    T.start = T.last = { x: t.clientX, y: t.clientY };
    T.startTime = performance.now();
    T.moved = false;
    T.longArmed = false;
    T.dragging = false;
    clearTimeout(T.longTimer);
    T.longTimer = setTimeout(onLongPress, LONG_PRESS_MS);
    clearTimeout(T.downTimer);
    // 直接點模式：按下＝左鍵按下（稍等一下，避免雙指手勢誤按）
    if (prefs.mouseMode === 'direct') T.downTimer = setTimeout(directDown, DIRECT_DOWN_DELAY);
  } else if (n === 2) {
    clearTimeout(T.longTimer);
    clearTimeout(T.downTimer);
    if (T.dragging) { button(0, false); T.dragging = false; }
    const [a, b] = [e.touches[0], e.touches[1]];
    T.mode = 'two';
    T.d0 = T.dLast = dist(a, b);
    T.c0 = T.cLast = mid(a, b);
    T.startTime = performance.now();
    T.moved = false;
    T.scale0 = S.scale; T.ox0 = S.ox; T.oy0 = S.oy;
  } else if (n >= 3) {
    clearTimeout(T.longTimer);
    if (T.mode !== 'three') { T.mode = 'three'; T.startTime = performance.now(); T.moved = false; }
  }
}

function onLongPress() {
  if (T.mode !== 'one' || T.moved) return;
  T.longArmed = true;
  ripple(T.start.x, T.start.y);
  native('haptic', 'medium');
  if (navigator.vibrate) navigator.vibrate(25);
}

const DIRECT_DOWN_DELAY = 70;
/** 直接點模式：移到手指位置並按下左鍵（連點位置相近時對齊，讓 Windows 判定雙擊） */
function directDown() {
  clearTimeout(T.downTimer);
  if (T.mode !== 'one' || T.dragging) return;
  const now = performance.now();
  const pt = T.start;
  let r = toRemote(pt.x, pt.y);
  const lt = T.lastTap;
  if (lt && now - lt.time < 450 && Math.hypot(pt.x - lt.x, pt.y - lt.y) < 30) r = { x: lt.rx, y: lt.ry };
  T.lastTap = { time: now, x: pt.x, y: pt.y, rx: r.x, ry: r.y };
  moveTo(r.x, r.y);
  button(0, true);
  T.dragging = true;
}

function onTouchMove(e) {
  e.preventDefault();
  if (!S.authed) return;
  if (T.mode === 'one' && e.touches.length === 1) {
    const t = e.touches[0];
    const p = { x: t.clientX, y: t.clientY };
    if (!T.moved) {
      if (Math.hypot(p.x - T.start.x, p.y - T.start.y) < MOVE_THRESHOLD) return;
      T.moved = true;
      clearTimeout(T.longTimer);
      if (prefs.mouseMode === 'direct') {
        directDown(); // 滑動 → 左鍵按著拖曳
      } else if (T.longArmed) {
        // 長按後移動 → 按住左鍵拖曳
        T.dragging = true;
        button(0, true);
        native('haptic', 'light');
      }
    }
    const dx = p.x - T.last.x, dy = p.y - T.last.y;
    T.last = p;
    if (prefs.mouseMode === 'trackpad') {
      const v = Math.hypot(dx, dy);
      const accel = 1 + Math.min(2.5, v / 14); // 移動越快倍率越高
      const k = (prefs.speed * accel) / S.scale * 0.6;
      moveTo(S.cx + dx * k, S.cy + dy * k);
      if (S.userZoomed || S.kbdOpen || S.vkOpen) ensureCursorVisible();
    } else {
      const r = toRemote(p.x, p.y);
      moveTo(r.x, r.y);
    }
  } else if (T.mode === 'two' && e.touches.length >= 2) {
    twoFingerMove(e.touches[0], e.touches[1]);
  } else if (T.mode === 'three') {
    T.moved = true;
  }
}

function twoFingerMove(a, b) {
  const d = dist(a, b);
  const c = mid(a, b);
  if (!T.moved && (Math.abs(d - T.d0) > 10 || Math.hypot(c.x - T.c0.x, c.y - T.c0.y) > 10)) {
    T.moved = true;
  }
  if (!T.moved) return;

  if (prefs.pinchMode === 'zoom') {
    // 縮放模式：雙指縮放畫面 + 平移
    const maxScale = Math.max(S.fitScale * 8, 2.5);
    const ns = Math.max(S.fitScale, Math.min(maxScale, T.scale0 * (d / T.d0)));
    const rx = (T.c0.x - T.ox0) / T.scale0;
    const ry = (T.c0.y - T.oy0) / T.scale0;
    S.scale = ns;
    S.ox = c.x - rx * ns;
    S.oy = c.y - ry * ns;
    S.userZoomed = ns > S.fitScale * 1.02;
    clampView();
    applyView();
  } else {
    // 滾輪模式：張開＝往上、收合＝往下；雙指上下滑動也會捲動
    const k = 3 * prefs.scrollSpeed;
    const dd = d - T.dLast;
    const dcy = c.y - T.cLast.y;
    const dcx = c.x - T.cLast.x;
    const dir = prefs.natural ? 1 : -1;
    addWheel(-dcx * k * dir, dd * k * 1.6 + dcy * k * dir);
  }
  T.dLast = d;
  T.cLast = c;
}

function onTouchEnd(e) {
  e.preventDefault();
  if (!S.authed) return;
  const remaining = e.touches.length;
  const dt = performance.now() - T.startTime;

  if (T.mode === 'one' && prefs.mouseMode === 'direct') {
    clearTimeout(T.longTimer);
    if (!T.dragging && !T.moved) directDown(); // 很快的輕點：計時器還沒觸發
    if (T.dragging) button(0, false);
    if (T.longArmed && !T.moved) click(1); // 按住不動再放開 → 右鍵
    T.dragging = false;
    T.mode = remaining ? 'ignore' : 'none';
  } else if (T.mode === 'one') {
    clearTimeout(T.longTimer);
    if (T.dragging) {
      button(0, false);
      native('haptic', 'light');
    } else if (T.longArmed && !T.moved) {
      // 長按後直接放開 → 右鍵
      if (prefs.mouseMode === 'direct') { const r = toRemote(T.start.x, T.start.y); moveTo(r.x, r.y); }
      click(1);
    } else if (!T.moved && dt < TAP_MS) {
      tap(T.start);
    }
    T.dragging = false;
    T.mode = remaining ? 'ignore' : 'none';
  } else if (T.mode === 'two') {
    if (!T.moved && dt < TAP_MS + 80 && T.maxTouches === 2) {
      // 雙指輕點 → 右鍵
      if (prefs.mouseMode === 'direct') { const r = toRemote(T.c0.x, T.c0.y); moveTo(r.x, r.y); }
      click(1);
      native('haptic', 'light');
    }
    flushInput();
    T.mode = remaining ? 'ignore' : 'none';
  } else if (T.mode === 'three') {
    if (remaining === 0) {
      if (!T.moved && dt < 450) VK.toggle();
      T.mode = 'none';
    }
  } else if (T.mode === 'ignore' && remaining === 0) {
    T.mode = 'none';
  }
  if (remaining === 0) T.maxTouches = 0;
}

function tap(pt) {
  const now = performance.now();
  if (prefs.mouseMode === 'direct') {
    let r = toRemote(pt.x, pt.y);
    // 連續輕點位置相近時對齊到同一點，讓 Windows 判定為雙擊
    const lt = T.lastTap;
    if (lt && now - lt.time < 400 && Math.hypot(pt.x - lt.x, pt.y - lt.y) < 30) r = { x: lt.rx, y: lt.ry };
    moveTo(r.x, r.y);
    T.lastTap = { time: now, x: pt.x, y: pt.y, rx: r.x, ry: r.y };
  }
  click(0);
}

stage.addEventListener('touchstart', onTouchStart, { passive: false });
stage.addEventListener('touchmove', onTouchMove, { passive: false });
stage.addEventListener('touchend', onTouchEnd, { passive: false });
stage.addEventListener('touchcancel', onTouchEnd, { passive: false });
// 阻止 Safari 自己的縮放手勢
['gesturestart', 'gesturechange', 'gestureend'].forEach((n) =>
  document.addEventListener(n, (e) => e.preventDefault(), { passive: false }));
document.addEventListener('dblclick', (e) => e.preventDefault());

// ───────────────────────── 滑鼠（桌面瀏覽器 / iPad 觸控板） ─────────────────────────
const MOUSE_BUTTON = { 0: 0, 1: 2, 2: 1 };
stage.addEventListener('pointermove', (e) => {
  if (e.pointerType !== 'mouse' || !S.authed) return;
  const r = toRemote(e.clientX, e.clientY);
  moveTo(r.x, r.y);
});
stage.addEventListener('pointerdown', (e) => {
  if (e.pointerType !== 'mouse' || !S.authed) return;
  e.preventDefault();
  stage.setPointerCapture(e.pointerId);
  const r = toRemote(e.clientX, e.clientY);
  moveTo(r.x, r.y);
  const b = MOUSE_BUTTON[e.button];
  if (b !== undefined) button(b, true);
});
stage.addEventListener('pointerup', (e) => {
  if (e.pointerType !== 'mouse' || !S.authed) return;
  const b = MOUSE_BUTTON[e.button];
  if (b !== undefined) button(b, false);
});
stage.addEventListener('contextmenu', (e) => e.preventDefault());
stage.addEventListener('wheel', (e) => {
  if (!S.authed) return;
  e.preventDefault();
  if (e.ctrlKey && prefs.pinchMode === 'zoom') {
    // 觸控板雙指縮放（瀏覽器以 ctrl+wheel 回報）
    const ns = Math.max(S.fitScale, Math.min(Math.max(S.fitScale * 8, 2.5), S.scale * Math.exp(-e.deltaY / 100)));
    const r = toRemote(e.clientX, e.clientY);
    S.scale = ns; S.ox = e.clientX - r.x * ns; S.oy = e.clientY - r.y * ns;
    S.userZoomed = ns > S.fitScale * 1.02;
    clampView(); applyView();
    return;
  }
  const unit = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 400 : 1;
  addWheel(e.deltaX * unit * 1.2, -e.deltaY * unit * 1.2);
}, { passive: false });

// ───────────────────────── 實體鍵盤（桌面瀏覽器 / iPad 外接鍵盤） ─────────────────────────
const downCodes = new Set();
function isFormField(el) {
  return el && el !== kb && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT');
}
window.addEventListener('keydown', (e) => {
  if (!S.authed || e.target === kb || isFormField(e.target) || !e.code) return;
  e.preventDefault();
  downCodes.add(e.code);
  keyEvent(e.code, true);
});
window.addEventListener('keyup', (e) => {
  if (!S.authed || e.target === kb || isFormField(e.target) || !e.code) return;
  e.preventDefault();
  if (downCodes.delete(e.code)) keyEvent(e.code, false);
});
window.addEventListener('blur', () => {
  if (downCodes.size) { downCodes.clear(); send({ t: 'release_all' }); }
});

// ───────────────────────── 螢幕鍵盤（隱藏 textarea） ─────────────────────────
const SENTINEL = ' ';
let composing = false;
let lastComposed = '', lastComposedAt = 0;

function resetKb() { kb.value = SENTINEL; try { kb.setSelectionRange(1, 1); } catch (_) {} }

function openKeyboard() {
  resetKb();
  kb.focus();
  S.kbdOpen = true;
  $('#btnKbd').classList.add('on');
}
function closeKeyboard() {
  kb.blur();
  S.kbdOpen = false;
  $('#btnKbd').classList.remove('on');
}
function toggleKeyboard() { S.kbdOpen ? closeKeyboard() : openKeyboard(); }

kb.addEventListener('blur', () => {
  S.kbdOpen = false;
  $('#btnKbd').classList.remove('on');
  setTimeout(onViewportChange, 300);
});
kb.addEventListener('compositionstart', () => { composing = true; });
kb.addEventListener('compositionend', (e) => {
  composing = false;
  if (e.data) {
    typeText(e.data);
    lastComposed = e.data;
    lastComposedAt = performance.now();
  }
  setTimeout(resetKb, 0);
});
kb.addEventListener('beforeinput', (e) => {
  const t = e.inputType || '';
  if (composing || e.isComposing || t.includes('Composition')) return;
  if (t === 'insertText' || t === 'insertReplacementText' || t === 'insertFromPaste') {
    e.preventDefault();
    const d = e.data || (e.dataTransfer && e.dataTransfer.getData('text/plain')) || '';
    if (!d) return;
    if (d === lastComposed && performance.now() - lastComposedAt < 100) return;
    typeText(d);
  } else if (t === 'insertLineBreak' || t === 'insertParagraph') {
    e.preventDefault();
    tapKey('Enter');
  } else if (t.startsWith('deleteContentBackward') || t.startsWith('deleteWordBackward') || t === 'deleteSoftLineBackward') {
    e.preventDefault();
    tapKey('Backspace');
  } else if (t.startsWith('deleteContentForward') || t.startsWith('deleteWordForward')) {
    e.preventDefault();
    tapKey('Delete');
  }
});
kb.addEventListener('input', () => { if (!composing) resetKb(); });

// 外接鍵盤在輸入框聚焦時的特殊鍵 / 組合鍵
const KB_SPECIAL = new Set(['Escape', 'Tab', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End',
  'PageUp', 'PageDown', 'Delete', 'Backspace', 'Enter', 'Insert',
  'F1', 'F2', 'F3', 'F4', 'F5', 'F6', 'F7', 'F8', 'F9', 'F10', 'F11', 'F12']);
kb.addEventListener('keydown', (e) => {
  if (!S.authed || e.isComposing || e.keyCode === 229 || composing) return;
  const code = e.code || (KB_SPECIAL.has(e.key) ? e.key : '');
  if (!code) return;
  const hasMod = e.ctrlKey || e.altKey || e.metaKey;
  if (KB_SPECIAL.has(code) || hasMod) {
    e.preventDefault();
    const mods = [];
    if (e.ctrlKey) mods.push('ControlLeft');
    if (e.altKey) mods.push('AltLeft');
    if (e.metaKey) mods.push('MetaLeft');
    if (e.shiftKey && hasMod) mods.push('ShiftLeft');
    if (/^(Control|Alt|Meta|Shift)/.test(code)) return;
    combo([...mods, ...[...S.mods], code]);
  }
});

// ───────────────── 自訂螢幕鍵盤（類似 Chrome 遠端桌面：送實體按鍵，中文由電腦的輸入法處理） ─────────────────
const VK = (() => {
  const el = $('#vkbd');
  const k = (c, l, w = 1, x = {}) => ({ c, l, w, ...x });
  const letters = (s) => s.split(' ').map((ch) => k('Key' + ch.toUpperCase(), ch));
  const SYM = {
    Minus: ['-', '_'], Equal: ['=', '+'], BracketLeft: ['[', '{'], BracketRight: [']', '}'], Backslash: ['\\', '|'],
    Semicolon: [';', ':'], Quote: ["'", '"'], Backquote: ['`', '~'], Comma: [',', '<'], Period: ['.', '>'], Slash: ['/', '?'],
  };
  const sym = (c) => k(c, SYM[c][0], 1, { s: SYM[c][1] });
  const digits = '1234567890'.split('').map((d, i) => k('Digit' + d, d, 1, { s: '!@#$%^&*()'[i] }));
  const gap = (w) => ({ t: 'gap', w });
  const mod = (c, l, w) => ({ t: 'mod', c, l, w });
  const layerKey = (to, l) => ({ t: 'layer', to, l, w: 1.3 });
  const SHIFT = mod('ShiftLeft', '⇧', 1.4);
  const BSP = k('Backspace', '⌫', 1.4, { r: 1 });
  const ENTER = k('Enter', '⏎', 1.6, { cls: 'enter' });
  const mods3 = [mod('ControlLeft', 'Ctrl', 1.15), mod('MetaLeft', '⊞', 1.05), mod('AltLeft', 'Alt', 1.15)];
  const bottom = (lk) => [lk, ...mods3, k('Space', '', 3.4, { r: 1 }), { t: 'ime', l: '中/英', w: 1.2 }, ENTER];
  const TOP = [k('Escape', 'Esc'), k('Tab', 'Tab'), { t: 'layer', to: 'fn', l: 'Fn' },
    k('ArrowLeft', '←', 1, { r: 1 }), k('ArrowUp', '↑', 1, { r: 1 }), k('ArrowDown', '↓', 1, { r: 1 }),
    k('ArrowRight', '→', 1, { r: 1 }), { t: 'hide', l: '⌨▾' }];
  const LAYERS = {
    abc: [
      letters('q w e r t y u i o p'),
      [gap(0.5), ...letters('a s d f g h j k l'), gap(0.5)],
      [SHIFT, ...letters('z x c v b n m'), BSP],
      bottom(layerKey('num', '?123')),
    ],
    num: [
      digits,
      ['Minus', 'Equal', 'BracketLeft', 'BracketRight', 'Backslash', 'Semicolon', 'Quote', 'Backquote'].map(sym),
      [SHIFT, ...['Comma', 'Period', 'Slash'].map(sym), k('Delete', 'Del', 1.2, { r: 1 }), BSP],
      bottom(layerKey('abc', 'ABC')),
    ],
    fn: [
      [1, 2, 3, 4, 5, 6].map((n) => k('F' + n, 'F' + n)),
      [7, 8, 9, 10, 11, 12].map((n) => k('F' + n, 'F' + n)),
      [k('Insert', 'Ins'), k('Home', 'Home'), k('PageUp', 'PgUp'), k('Delete', 'Del', 1, { r: 1 }),
        k('End', 'End'), k('PageDown', 'PgDn'), k('PrintScreen', 'PrtSc')],
      [layerKey('abc', 'ABC'), ...mods3, { ...SHIFT, w: 1.2 }, { t: 'ios', l: '📱 iOS 輸入', w: 2.6 }, ENTER],
    ],
  };

  const st = { open: false, layer: 'abc', mods: new Map(), modTapAt: {}, held: new Map() };
  const shiftOn = () => st.mods.has('ShiftLeft') || S.mods.has('ShiftLeft');

  function keyHtml(d) {
    const b = document.createElement('button');
    b.className = 'vk';
    b.style.flexGrow = d.w || 1;
    b._def = d;
    if (d.t === 'gap') { b.classList.add('gap'); return b; }
    if (d.t) b.classList.add('act');
    if (d.cls) b.classList.add(d.cls);
    if (d.t === 'mod') {
      const m = st.mods.get(d.c);
      if (m === 1) b.classList.add('once');
      if (m === 2) b.classList.add('lock');
    }
    if (d.t === 'layer' && d.to === st.layer) b.classList.add('once');
    let label = d.l;
    if (!d.t && /^Key/.test(d.c) && shiftOn()) label = label.toUpperCase();
    if (d.s) {
      if (shiftOn()) label = d.s;
      else { const a = document.createElement('span'); a.className = 'alt'; a.textContent = d.s; b.appendChild(a); }
    }
    b.appendChild(document.createTextNode(label));
    return b;
  }

  function render() {
    el.innerHTML = '';
    const inner = document.createElement('div');
    inner.className = 'vk-in';
    [TOP, ...LAYERS[st.layer]].forEach((row, i) => {
      const r = document.createElement('div');
      r.className = 'vk-row' + (i === 0 ? ' top' : '');
      row.forEach((d) => r.appendChild(keyHtml(d)));
      inner.appendChild(r);
    });
    el.appendChild(inner);
  }

  function relayout() {
    document.documentElement.style.setProperty('--kbh', st.open ? el.offsetHeight + 'px' : '0px');
    if (!S.w) return;
    if (st.open) { clampView(); applyView(); ensureCursorVisible(); }
    else if (!S.userZoomed) fit();
    else { clampView(); applyView(); }
    placeFab();
  }

  function open() {
    if (S.kbdOpen) closeKeyboard();
    $('#keysPanel').hidden = true;
    $('#settingsPanel').hidden = true;
    st.open = true;
    S.vkOpen = true;
    render();
    el.hidden = false;
    $('#btnKbd').classList.add('on');
    updateButtons();
    relayout();
  }
  function close() {
    if (!st.open) return;
    releaseAllHeld();
    st.open = false;
    S.vkOpen = false;
    el.hidden = true;
    $('#btnKbd').classList.remove('on');
    relayout();
  }

  function activeMods() { return [...new Set([...st.mods.keys(), ...S.mods])]; }

  function down(d, pid) {
    const mods = activeMods();
    mods.forEach((m) => keyEvent(m, true));
    keyEvent(d.c, true);
    const h = { c: d.c, mods, timer: 0 };
    if (d.r) {
      // 按住重複（Windows 不會替注入的按鍵自動重複，所以由這裡送）
      h.timer = setTimeout(function rep() { keyEvent(d.c, true); h.timer = setTimeout(rep, 45); }, 420);
    }
    st.held.set(pid, h);
  }
  function up(pid) {
    const h = st.held.get(pid);
    if (!h) return;
    st.held.delete(pid);
    clearTimeout(h.timer);
    keyEvent(h.c, false);
    [...h.mods].reverse().forEach((m) => keyEvent(m, false));
    // 單次修飾鍵用過就放開；鎖定（連點兩下）的保留
    let changed = false;
    for (const [m, v] of st.mods) if (v === 1) { st.mods.delete(m); changed = true; }
    if (S.mods.size) { clearMods(); changed = true; }
    if (changed) render();
  }
  function releaseAllHeld() { [...st.held.keys()].forEach(up); }

  function tapMod(c) {
    const now = performance.now();
    const cur = st.mods.get(c) || 0;
    if (cur === 0) st.mods.set(c, 1);
    else if (cur === 1 && now - (st.modTapAt[c] || 0) < 400) st.mods.set(c, 2);
    else st.mods.delete(c);
    st.modTapAt[c] = now;
    render();
  }

  el.addEventListener('touchstart', (e) => e.preventDefault(), { passive: false });
  el.addEventListener('contextmenu', (e) => e.preventDefault());
  el.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    const b = e.target.closest('.vk');
    if (!b || !b._def || b._def.t === 'gap') return;
    const d = b._def;
    native('haptic', 'light');
    b.classList.add('down');
    b._pid = e.pointerId;
    if (!d.t) down(d, e.pointerId);
    else if (d.t === 'mod') tapMod(d.c);
  });
  const onUp = (e) => {
    up(e.pointerId);
    const b = [...el.querySelectorAll('.vk.down')].find((x) => x._pid === e.pointerId);
    if (!b) return;
    b.classList.remove('down');
    const d = b._def;
    if (e.type !== 'pointerup') return;
    if (d.t === 'layer') { st.layer = st.layer === d.to && d.to === 'fn' ? 'abc' : d.to; render(); relayout(); }
    else if (d.t === 'hide') close();
    else if (d.t === 'ime') combo((prefs.imeKey || 'ShiftRight').split('+')); // 微軟注音：單按 Shift 切換中英
    else if (d.t === 'ios') { close(); openKeyboard(); }
  };
  window.addEventListener('pointerup', onUp);
  window.addEventListener('pointercancel', onUp);

  return { open, close, toggle: () => (st.open ? close() : open()), isOpen: () => st.open, release: releaseAllHeld };
})();

// ───────────────────────── UI ─────────────────────────
function onTap(el, fn) {
  // 用 touchstart/touchend 並 preventDefault：按按鈕不會讓鍵盤收起
  el.addEventListener('touchstart', (e) => { e.preventDefault(); e.stopPropagation(); el.classList.add('pressed'); }, { passive: false });
  el.addEventListener('touchend', (e) => {
    e.preventDefault(); e.stopPropagation();
    el.classList.remove('pressed');
    const t = e.changedTouches[0];
    const r = el.getBoundingClientRect();
    if (t.clientX >= r.left - 10 && t.clientX <= r.right + 10 && t.clientY >= r.top - 10 && t.clientY <= r.bottom + 10) fn(e);
  }, { passive: false });
  el.addEventListener('touchcancel', () => el.classList.remove('pressed'));
  el.addEventListener('mousedown', (e) => e.preventDefault());
  el.addEventListener('click', (e) => { e.preventDefault(); fn(e); });
}

function showUI(on) {
  $('#toolbar').hidden = !on;
  $('#pinchFab').hidden = !on;
  cursorEl.classList.toggle('hidden', !on);
  if (!on) { $('#keysPanel').hidden = true; $('#settingsPanel').hidden = true; }
  updateButtons();
}

function updateButtons() {
  $('#btnMouse').textContent = prefs.mouseMode === 'trackpad' ? '🖱 觸控板' : '👆 直接點';
  const fab = $('#pinchFab');
  fab.classList.toggle('zoom', prefs.pinchMode === 'zoom');
  fab.innerHTML = prefs.pinchMode === 'zoom' ? '🔍<br>縮放' : '⇕<br>滾輪';
  $('#btnKeys').classList.toggle('on', !$('#keysPanel').hidden);
  $('#btnSettings').classList.toggle('on', !$('#settingsPanel').hidden);
}

let toastTimer = 0;
function toast(msg) {
  const t = $('#toast');
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.hidden = true; }, 1600);
}

function setStatus(msg) {
  const s = $('#status');
  s.hidden = !msg;
  if (msg) s.textContent = msg;
}

onTap($('#tbHandle'), () => $('#toolbar').classList.toggle('collapsed'));
onTap($('#btnMouse'), () => {
  prefs.mouseMode = prefs.mouseMode === 'trackpad' ? 'direct' : 'trackpad';
  savePrefs(); updateButtons();
  toast(prefs.mouseMode === 'trackpad' ? '觸控板模式：手指移動游標，輕點＝點擊' : '直接點擊模式：點哪裡就按哪裡');
});
function placeFab() {
  const fab = $('#pinchFab');
  if (!prefs.fabPos) { fab.style.left = fab.style.top = ''; return; }
  const v = viewport(), s = 58, m = 6;
  const x = Math.max(m, Math.min(v.w - s - m, prefs.fabPos.x * innerWidth - s / 2));
  const y = Math.max(m, Math.min(v.h - s - m, prefs.fabPos.y * innerHeight - s / 2));
  fab.style.left = x + 'px'; fab.style.top = y + 'px';
  fab.style.right = 'auto'; fab.style.bottom = 'auto';
}
// 「滾輪 / 縮放」按鈕：輕點切換，拖曳可移動位置（會記住）
function bindFab(fab, onClick) {
  let start = null, dragging = false;
  fab.addEventListener('touchstart', (e) => e.preventDefault(), { passive: false });
  fab.addEventListener('pointerdown', (e) => {
    e.preventDefault();
    start = { x: e.clientX, y: e.clientY };
    dragging = false;
    fab.setPointerCapture(e.pointerId);
    fab.classList.add('pressed');
  });
  fab.addEventListener('pointermove', (e) => {
    if (!start) return;
    if (!dragging && Math.hypot(e.clientX - start.x, e.clientY - start.y) > 8) dragging = true;
    if (dragging) {
      prefs.fabPos = { x: e.clientX / innerWidth, y: e.clientY / innerHeight };
      placeFab();
    }
  });
  const end = (e) => {
    if (!start) return;
    fab.classList.remove('pressed');
    const wasDrag = dragging;
    start = null; dragging = false;
    if (wasDrag) savePrefs();
    else if (e.type === 'pointerup') onClick();
  };
  fab.addEventListener('pointerup', end);
  fab.addEventListener('pointercancel', end);
}
placeFab();
bindFab($('#pinchFab'), () => {
  prefs.pinchMode = prefs.pinchMode === 'scroll' ? 'zoom' : 'scroll';
  savePrefs(); updateButtons();
  native('haptic', 'light');
  toast(prefs.pinchMode === 'zoom' ? '雙指：縮放 / 移動畫面' : '雙指：張開＝滾輪上、收合＝滾輪下');
});
onTap($('#btnKbd'), () => VK.toggle());
onTap($('#btnKeys'), () => {
  $('#keysPanel').hidden = !$('#keysPanel').hidden;
  $('#settingsPanel').hidden = true;
  VK.close();
  updateButtons();
});
onTap($('#btnSettings'), () => {
  $('#settingsPanel').hidden = !$('#settingsPanel').hidden;
  $('#keysPanel').hidden = true;
  VK.close();
  updateButtons();
});
onTap($('#btnFit'), () => { fit(); toast('適應畫面'); });
onTap($('#btnScreen'), () => {
  const n = S.monitors || 1;
  const next = S.monitor < 0 ? 0 : (S.monitor + 1 >= n ? -1 : S.monitor + 1);
  S.wantMonitor = true;
  send({ t: 'select_monitor', index: next });
  toast(next < 0 ? '顯示全部螢幕' : `螢幕 ${next + 1} / ${n}`);
});
onTap($('#btnClose'), () => { if (confirm('中斷連線？')) disconnect(); });

document.querySelectorAll('#keysPanel [data-key]').forEach((b) => onTap(b, () => tapKey(b.dataset.key)));
document.querySelectorAll('#keysPanel [data-combo]').forEach((b) => onTap(b, () => combo(b.dataset.combo.split('+'))));
document.querySelectorAll('#keysPanel [data-special="cad"]').forEach((b) => onTap(b, () => {
  send({ t: 'ctrl_alt_del' });
  clearMods();
  toast('已送出 Ctrl+Alt+Del');
}));
document.querySelectorAll('#keysPanel [data-mod]').forEach((b) => onTap(b, () => {
  const m = b.dataset.mod;
  if (S.mods.has(m)) S.mods.delete(m); else S.mods.add(m);
  b.classList.toggle('latched', S.mods.has(m));
}));

// 設定
function bindRange(id, labelId, key, fmt, onChange) {
  const el = $(id);
  el.value = prefs[key];
  const upd = () => { $(labelId).textContent = fmt(prefs[key]); };
  upd();
  el.addEventListener('input', () => { prefs[key] = +el.value; upd(); });
  el.addEventListener('change', () => { savePrefs(); onChange && onChange(); });
}
bindRange('#sQuality', '#qVal', 'quality', (v) => v, () => send({ t: 'config', quality: prefs.quality }));
bindRange('#sFps', '#fVal', 'fps', (v) => v, () => send({ t: 'config', fps: prefs.fps }));
bindRange('#sSpeed', '#spVal', 'speed', (v) => v.toFixed(1) + 'x');
bindRange('#sScroll', '#scVal', 'scrollSpeed', (v) => v.toFixed(1) + 'x');
$('#sNatural').checked = prefs.natural;
$('#sImeKey').value = prefs.imeKey || 'ShiftRight';
$('#sImeKey').addEventListener('change', (e) => { prefs.imeKey = e.target.value; savePrefs(); });
$('#sNatural').addEventListener('change', (e) => { prefs.natural = e.target.checked; savePrefs(); });
onTap($('#sRefresh'), () => { send({ t: 'refresh' }); toast('已要求完整畫面'); });
onTap($('#sRelease'), () => { send({ t: 'release_all' }); clearMods(); toast('已放開所有按鍵'); });

// 從背景回來時，連線可能早已斷掉但沒收到通知：要一張完整畫面，沒回應就重連
let aliveTimer = 0;
function checkAlive() {
  clearTimeout(aliveTimer);
  const ws = S.ws, t0 = performance.now();
  send({ t: 'refresh' });
  send({ t: 'ack' });
  aliveTimer = setTimeout(() => {
    if (S.ws !== ws || !S.authed || document.hidden || S.lastMsg > t0) return;
    S.authed = false;
    S.retry = 1; // 大於 0：這次失敗會繼續重試，不會跳回登入頁
    connect(S.target);
  }, 2500);
}

// 背景 / 前景
document.addEventListener('visibilitychange', () => {
  // 看不到畫面時請主機暫停傳送，回來時主機會重送整張（舊版主機不認得會忽略）
  if (document.hidden) {
    VK.release();
    send({ t: 'release_all' });
    send({ t: 'visibility', hidden: true });
  } else if (S.authed) {
    send({ t: 'visibility', hidden: false });
    checkAlive();
  } else if (S.everAuthed && !S.authed && !S.manualClose && S.target) {
    S.retry = 1; // 大於 0：這次失敗會繼續重試，不會跳回登入頁
    connect(S.target);
  }
});

// ───────────────────────── 登入 / 主機清單 ─────────────────────────
function loginError(msg) {
  showLogin();
  $('#loginMsg').textContent = msg || '';
}

function loadHosts() { return JSON.parse(store.get('td.hosts') || '[]'); }
function saveHosts(h) { store.set('td.hosts', JSON.stringify(h)); }

function showLogin() {
  setStatus(null);
  $('#login').hidden = false;
  $('#loginMsg').textContent = '';
  if (IS_APP) {
    $('#quickForm').hidden = true;
    $('#hostForm').hidden = true;
    $('#hostList').hidden = false;
    renderHosts();
  } else {
    $('#quickForm').hidden = false;
    $('#quickHost').textContent = location.host;
  }
}

function renderHosts() {
  const ul = $('#hosts');
  ul.innerHTML = '';
  const hosts = loadHosts();
  if (!hosts.length) {
    const li = document.createElement('li');
    li.className = 'empty';
    li.textContent = '尚未新增主機';
    ul.appendChild(li);
  }
  hosts.forEach((h) => {
    const li = document.createElement('li');
    li.innerHTML = '<div class="info"><div class="name"></div><div class="addr"></div></div><button class="edit" aria-label="編輯">✎</button>';
    li.querySelector('.name').textContent = h.name || h.addr;
    li.querySelector('.addr').textContent = normalizeAddr(h.addr);
    li.addEventListener('click', (e) => {
      if (e.target.closest('.edit')) { editHost(h); return; }
      $('#loginMsg').textContent = '';
      if (!h.pw) { editHost(h, true); $('#loginMsg').textContent = '請輸入連線密碼'; return; }
      connect({ id: h.id, addr: h.addr, pw: h.pw });
    });
    ul.appendChild(li);
  });
}

let editingId = null;
function editHost(h, focusPw) {
  editingId = h ? h.id : null;
  $('#hostList').hidden = true;
  $('#hostForm').hidden = false;
  $('#hfName').value = h ? h.name : '';
  $('#hfAddr').value = h ? h.addr : '';
  $('#hfPw').value = h ? h.pw : '';
  $('#hfDelete').hidden = !h;
  if (focusPw) setTimeout(() => $('#hfPw').focus(), 50);
}

$('#addHost').addEventListener('click', () => editHost(null));
$('#hfCancel').addEventListener('click', showLogin);
$('#hfDelete').addEventListener('click', () => {
  if (!confirm('刪除此主機？')) return;
  saveHosts(loadHosts().filter((x) => x.id !== editingId));
  showLogin();
});
$('#hostForm').addEventListener('submit', (e) => {
  e.preventDefault();
  const addr = $('#hfAddr').value.trim();
  if (!addr) { $('#loginMsg').textContent = '請輸入主機位址'; return; }
  const hosts = loadHosts();
  const item = { id: editingId || String(Date.now()), name: $('#hfName').value.trim(), addr, pw: $('#hfPw').value };
  const i = hosts.findIndex((x) => x.id === item.id);
  if (i >= 0) hosts[i] = item; else hosts.push(item);
  saveHosts(hosts);
  showLogin();
  $('#hfPw').blur();
  if (item.pw) connect({ id: item.id, addr: item.addr, pw: item.pw });
  else $('#loginMsg').textContent = '已儲存；點主機連線時會再詢問密碼';
});

$('#quickForm').addEventListener('submit', (e) => {
  e.preventDefault();
  const pw = $('#quickPw').value;
  $('#loginMsg').textContent = '';
  onAuthOk = () => {
    if ($('#quickRemember').checked) store.set('td.webpw', pw);
    else store.remove('td.webpw');
  };
  $('#quickPw').blur();
  connect({ addr: location.host, pw });
});

// 主畫面圖示（iOS 需要 PNG，從 SVG 即時產生）
function makeTouchIcon() {
  const img = new Image();
  img.onload = () => {
    const c = document.createElement('canvas');
    c.width = c.height = 180;
    c.getContext('2d').drawImage(img, 0, 0, 180, 180);
    try { $('#touchIcon').href = c.toDataURL('image/png'); } catch (_) {}
  };
  img.src = 'icon.svg';
}

// ───────────────────────── 啟動 ─────────────────────────
updateButtons();
showLogin();
if (IS_APP) {
  const last = loadHosts().find((x) => x.id === store.get('td.last'));
  if (last && last.pw) connect({ id: last.id, addr: last.addr, pw: last.pw });
} else {
  makeTouchIcon();
  const saved = store.get('td.webpw');
  if (saved) {
    $('#quickPw').value = saved;
    connect({ addr: location.host, pw: saved });
  }
}
