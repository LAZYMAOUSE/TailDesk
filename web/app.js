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
  speed: 1.6,
  scrollSpeed: 1.0,
  natural: true,
  quality: 70,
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
  ws.onopen = () => ws.send(JSON.stringify({ t: 'auth', password: target.pw }));
  ws.onmessage = (ev) => {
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
    .then(() => drawFrame(buf))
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
  return { w: vv ? vv.width : innerWidth, h: vv ? vv.height : innerHeight };
}

function fit() {
  if (!S.w) return;
  const v = viewport();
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
  cursorEl.style.transform = `translate(${S.ox + S.cx * S.scale}px,${S.oy + S.cy * S.scale}px)`;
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
  if (S.kbdOpen) ensureCursorVisible();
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
  longTimer: 0, longArmed: false, dragging: false,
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
  } else if (n === 2) {
    clearTimeout(T.longTimer);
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
  if (prefs.mouseMode === 'direct') {
    const r = toRemote(T.start.x, T.start.y);
    moveTo(r.x, r.y);
  }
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
      if (T.longArmed) {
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
      if (S.userZoomed || S.kbdOpen) ensureCursorVisible();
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

  if (T.mode === 'one') {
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
      if (!T.moved && dt < 450) toggleKeyboard();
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
onTap($('#pinchFab'), () => {
  prefs.pinchMode = prefs.pinchMode === 'scroll' ? 'zoom' : 'scroll';
  savePrefs(); updateButtons();
  native('haptic', 'light');
  toast(prefs.pinchMode === 'zoom' ? '雙指：縮放 / 移動畫面' : '雙指：張開＝滾輪上、收合＝滾輪下');
});
onTap($('#btnKbd'), toggleKeyboard);
onTap($('#btnKeys'), () => {
  $('#keysPanel').hidden = !$('#keysPanel').hidden;
  $('#settingsPanel').hidden = true;
  updateButtons();
});
onTap($('#btnSettings'), () => {
  $('#settingsPanel').hidden = !$('#settingsPanel').hidden;
  $('#keysPanel').hidden = true;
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
$('#sNatural').addEventListener('change', (e) => { prefs.natural = e.target.checked; savePrefs(); });
onTap($('#sRefresh'), () => { send({ t: 'refresh' }); toast('已要求完整畫面'); });
onTap($('#sRelease'), () => { send({ t: 'release_all' }); clearMods(); toast('已放開所有按鍵'); });

// 背景 / 前景
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    send({ t: 'release_all' });
  } else if (S.everAuthed && !S.authed && !S.manualClose && S.target) {
    S.retry = 0;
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
