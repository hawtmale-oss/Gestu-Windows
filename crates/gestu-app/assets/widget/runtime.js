(function(){
'use strict';
var THEME = __GESTU_THEME__;
function post(m){ try { m.gestu = 1; parent.postMessage(m, '*'); } catch (e) {} }

/* ---------- 1. shims ---------- */
function blocked(name){ return function(){ throw new Error(name + ' is disabled in Gestu widgets: widgets run offline.'); }; }
try { window.fetch = function(){ return Promise.reject(new TypeError('fetch is disabled in Gestu widgets: widgets run offline.')); }; } catch (e) {}
['XMLHttpRequest','WebSocket','EventSource','Worker','SharedWorker','RTCPeerConnection','webkitRTCPeerConnection'].forEach(function(k){
  try { Object.defineProperty(window, k, { value: blocked(k), configurable: false, writable: false }); } catch (e) {}
});
try { Object.defineProperty(Navigator.prototype, 'sendBeacon', { value: function(){ return false; }, configurable: false }); } catch (e) {}
try { Object.defineProperty(Navigator.prototype, 'serviceWorker', { get: function(){ return undefined; }, configurable: false }); } catch (e) {}
function memoryStorage(){
  var m = Object.create(null);
  return {
    getItem: function(k){ k = String(k); return k in m ? m[k] : null; },
    setItem: function(k, v){ m[String(k)] = String(v); },
    removeItem: function(k){ delete m[String(k)]; },
    clear: function(){ m = Object.create(null); },
    key: function(i){ return Object.keys(m)[i] || null; },
    get length(){ return Object.keys(m).length; }
  };
}
['localStorage','sessionStorage'].forEach(function(k){
  try { Object.defineProperty(window, k, { value: memoryStorage(), configurable: false }); } catch (e) {}
});
try { Object.defineProperty(window, 'indexedDB', { value: undefined, configurable: false }); } catch (e) {}
try { Object.defineProperty(Document.prototype, 'cookie', { get: function(){ return ''; }, set: function(){}, configurable: false }); } catch (e) {}
try { window.open = function(){ return null; }; } catch (e) {}
document.addEventListener('submit', function(e){ e.preventDefault(); }, true);
/* Tell the host whether this touch landed on a control. A control keeps the whole gesture (a slider
   drag must never turn into a chat scroll); anywhere else, a clearly vertical drag scrolls the chat. */
document.addEventListener('pointerdown', function(e){
  var t = e.target;
  // Range sliders are deliberately not "controls" here: they decide for themselves, below, once the
  // drag shows its direction, so a vertical swipe that starts on one still scrolls the chat.
  var control = t && t.closest ? t.closest('input:not([type=range]),select,textarea,button,label,a,[data-grab],[draggable=true],[contenteditable]') : null;
  post({ t: 'g', v: control ? 1 : 0 });
  if (isEditable(t)) post({ t: 'f', v: 1 });
}, true);
/* Text focus. The host keeps the frame unfocusable (a focused native view that detaches mid-layout
   crashes the app), and grants focus only while a real text field is being edited. */
function isEditable(el){
  if (!el || !el.closest) return false;
  return !!el.closest('input:not([type=range]):not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]):not([type=reset]):not([type=color]):not([type=file]):not([type=image]),textarea,[contenteditable]:not([contenteditable=false])');
}
document.addEventListener('focusin', function(e){ if (isEditable(e.target)) post({ t: 'f', v: 1 }); }, true);
document.addEventListener('focusout', function(e){ if (!isEditable(e.relatedTarget)) post({ t: 'f', v: 0 }); }, true);
/* Sliders that behave like a phone's own. The browser's range input jumps to wherever a finger lands,
   so a scroll that happened to start on a track moved the value. Here a slider moves only once the
   drag is clearly sideways, or on a deliberate tap; a vertical drag is left to the host to scroll. */
(function(){
  var SLOP = 6, active = null;
  function valueAt(r, x){
    var rect = r.getBoundingClientRect(), thumb = 22;
    var ratio = Math.max(0, Math.min(1, (x - rect.left - thumb / 2) / Math.max(1, rect.width - thumb)));
    var min = parseFloat(r.min || '0'), max = parseFloat(r.max || '100');
    var stepAttr = r.step, step = stepAttr === 'any' ? 0 : parseFloat(stepAttr || '1');
    var v = min + ratio * (max - min);
    if (step > 0) v = min + Math.round((v - min) / step) * step;
    v = Math.max(min, Math.min(max, v));
    return step > 0 ? parseFloat(v.toFixed(10)) : v;
  }
  function set(r, x, fireChange){
    var v = String(valueAt(r, x));
    if (r.value !== v) { r.value = v; r.dispatchEvent(new Event('input', { bubbles: true })); }
    if (fireChange) r.dispatchEvent(new Event('change', { bubbles: true }));
  }
  document.addEventListener('touchstart', function(e){
    var r = e.target && e.target.closest ? e.target.closest('input[type=range]') : null;
    if (!r || r.disabled || e.touches.length !== 1) { active = null; return; }
    e.preventDefault();
    var t = e.touches[0];
    active = { r: r, x: t.clientX, y: t.clientY, dragging: false, moved: false };
  }, { capture: true, passive: false });
  document.addEventListener('touchmove', function(e){
    if (!active) return;
    var t = e.touches[0], dx = Math.abs(t.clientX - active.x), dy = Math.abs(t.clientY - active.y);
    if (dx > SLOP || dy > SLOP) active.moved = true;
    if (!active.dragging && dx > SLOP && dx > dy) { active.dragging = true; active.r.classList.add('gestu-dragging'); }
    if (active.dragging) { e.preventDefault(); set(active.r, t.clientX, false); }
  }, { capture: true, passive: false });
  document.addEventListener('touchend', function(e){
    if (!active) return;
    var t = e.changedTouches[0];
    if (active.dragging) set(active.r, t.clientX, true);
    else if (!active.moved) set(active.r, t.clientX, true);
    active.r.classList.remove('gestu-dragging');
    active = null;
  }, true);
  document.addEventListener('touchcancel', function(){
    if (active) active.r.classList.remove('gestu-dragging');
    active = null;
  }, true);
})();
document.addEventListener('click', function(e){
  var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
  if (a && a.getAttribute('href').charAt(0) !== '#') e.preventDefault();
}, true);
/* Forward unconsumed mouse-wheel scrolls to the desktop host so hovering over an inline widget
   never traps chat transcript scrolling. */
document.addEventListener('wheel', function(e){
  if (!e || !e.deltaY || e.ctrlKey) return;
  var el = e.target;
  while (el && el !== document.body && el !== document.documentElement) {
    var st = window.getComputedStyle ? getComputedStyle(el) : null;
    var ov = st ? st.overflowY : '';
    if ((ov === 'auto' || ov === 'scroll') && el.scrollHeight > el.clientHeight + 1) {
      if ((e.deltaY < 0 && el.scrollTop > 0) || (e.deltaY > 0 && el.scrollTop + el.clientHeight < el.scrollHeight - 1)) return;
    }
    el = el.parentElement;
  }
  var de = document.documentElement;
  if (de && de.scrollHeight > window.innerHeight + 2) {
    var top = window.scrollY || de.scrollTop || 0;
    if ((e.deltaY < 0 && top > 0) || (e.deltaY > 0 && top + window.innerHeight < de.scrollHeight - 2)) return;
  }
  post({ t: 'w', v: e.deltaY });
}, { passive: true });

/* ---------- 2. bridge ---------- */
var G = window.Gestu = window.gestu = {};
G.theme = THEME;
var lastGestureAt = 0;
var lastSendAt = 0;
var GESTURE_WINDOW_MS = 750;
var SEND_COOLDOWN_MS = 800;
function noteTrustedGesture(e){
  if (e && e.isTrusted) lastGestureAt = Date.now();
}
document.addEventListener('pointerdown', noteTrustedGesture, true);
document.addEventListener('click', noteTrustedGesture, true);
document.addEventListener('keydown', noteTrustedGesture, true);
G.send = function(text){
  text = String(text == null ? '' : text).trim();
  if (!text) return false;
  var now = Date.now();
  var activated = !!(navigator.userActivation && navigator.userActivation.isActive) || (now - lastGestureAt <= GESTURE_WINDOW_MS);
  if (!activated || (now - lastSendAt) < SEND_COOLDOWN_MS) return false;
  lastGestureAt = 0;
  lastSendAt = now;
  post({ t: 'p', v: text, u: 1 });
  return true;
};
G.ask = G.send;
var lastH = -1;
var lastWinH = window.innerHeight || 0;
var lastWinW = window.innerWidth || 0;
var lastHeightPostAt = 0;
var vhLoopStreak = 0;
function measure(){
  var de = document.documentElement;
  if (!de || !document.body) return;
  var deRect = de.getBoundingClientRect();
  var bodyRect = document.body.getBoundingClientRect();
  var h = Math.ceil(Math.max(deRect.height, bodyRect.height));
  if (!isFinite(h) || h <= 0) return;
  var now = Date.now();
  var winH = window.innerHeight || 0;
  var winW = window.innerWidth || 0;
  var dWin = winH - lastWinH;
  var dW = winW - lastWinW;
  // Guard against viewport-height (`100vh` / `height: 100%`) feedback loops where growing the
  // host iframe causes `100vh` content + body padding to grow by the same amount every cycle.
  if (lastH > 0 && h > lastH && dW === 0 && dWin > 0 && (now - lastHeightPostAt) < 1000) {
    var dH = h - lastH;
    if (Math.abs(dH - dWin) <= 6) {
      lastWinH = winH;
      vhLoopStreak++;
      return;
    }
    if (dH <= dWin + 6) {
      vhLoopStreak++;
      if (vhLoopStreak >= 2) {
        lastWinH = winH;
        return;
      }
    } else {
      vhLoopStreak = 0;
    }
  } else if (dW !== 0 || dWin <= 0 || (now - lastHeightPostAt) >= 1000) {
    vhLoopStreak = 0;
  }
  lastWinH = winH;
  lastWinW = winW;
  if (Math.abs(h - lastH) > 1) {
    lastH = h;
    lastHeightPostAt = now;
    post({ t: 'h', v: h });
  }
}
G.resize = measure;
var pendingErrors = [];
function renderErrorBox(msg){
  if (!document.body) return false;
  var box = document.querySelector('.gestu-error');
  if (!box) { box = document.createElement('div'); box.className = 'gestu-error'; document.body.appendChild(box); }
  box.textContent = msg;
  measure();
  return true;
}
function flushPendingErrors(){
  if (!document.body || !pendingErrors.length) return;
  var combined = pendingErrors.join('\n');
  pendingErrors.length = 0;
  renderErrorBox(combined);
}
function showError(err){
  var msg = (err && (err.message || err)) + '';
  post({ t: 'e', v: msg });
  if (!document.body) {
    if (pendingErrors.length < 10) pendingErrors.push(msg);
    return;
  }
  renderErrorBox(msg);
}
window.addEventListener('error', function(e){ showError(e.error || e.message); });
window.addEventListener('unhandledrejection', function(e){ showError(e.reason); });
function startMeasuring(){
  flushPendingErrors();
  measure();
  try { var ro = new ResizeObserver(measure); ro.observe(document.documentElement); ro.observe(document.body); } catch (e) {}
  setTimeout(measure, 60); setTimeout(measure, 400); setTimeout(measure, 1200);
}
if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', startMeasuring); else startMeasuring();
window.addEventListener('load', measure);

/* ---------- 3. state ---------- */
G.q = function(s){ return document.querySelector(s); };
G.qa = function(s){ return Array.prototype.slice.call(document.querySelectorAll(s)); };
G.format = function(n, digits){
  if (typeof n !== 'number' || !isFinite(n)) return String(n);
  var d = digits;
  if (typeof d === 'string' && d !== '') d = parseInt(d, 10);
  var hasDigits = typeof d === 'number' && isFinite(d);
  var frac = hasDigits ? Math.max(0, Math.min(20, Math.round(d))) : (Math.abs(n) >= 100 ? 0 : Math.abs(n) >= 10 ? 1 : 2);
  return n.toLocaleString(undefined, { maximumFractionDigits: frac, minimumFractionDigits: hasDigits ? frac : 0 });
};
G.compact = function(n){
  if (typeof n !== 'number' || !isFinite(n)) return String(n);
  var a = Math.abs(n);
  if (a >= 1e9) return (n / 1e9).toFixed(a >= 1e10 ? 0 : 1) + 'B';
  if (a >= 1e6) return (n / 1e6).toFixed(a >= 1e7 ? 0 : 1) + 'M';
  if (a >= 1e3) return (n / 1e3).toFixed(a >= 1e4 ? 0 : 1) + 'k';
  return G.format(n);
};
var stores = [];
function coerce(el){
  if (el.type === 'checkbox') return !!el.checked;
  if (el.type === 'range' || el.type === 'number') { var x = parseFloat(el.value); return isNaN(x) ? 0 : x; }
  return el.value;
}
function formatBoundText(v, fmt, prefix, suffix){
  prefix = prefix || '';
  suffix = suffix || '';
  if (typeof v !== 'number' || !isFinite(v)) return prefix + String(v == null ? '' : v) + suffix;
  var f = fmt != null ? String(fmt).trim().toLowerCase() : '';
  var text;
  if (f === 'compact') {
    text = G.compact(v);
  } else if (f === 'currency' || f === 'dollar' || f === 'usd') {
    if (!prefix) prefix = '$';
    text = G.format(v, 2);
  } else if (f === 'percent' || f === 'pct') {
    if (!suffix) suffix = '%';
    text = G.format(v, 1);
  } else if (f === 'int' || f === 'integer') {
    text = G.format(v, 0);
  } else if (f !== '') {
    var parsed = parseInt(f, 10);
    text = isNaN(parsed) ? G.format(v, null) : G.format(v, parsed);
  } else {
    text = G.format(v, null);
  }
  return prefix + text + suffix;
}
function syncBindings(store){
  G.qa('[data-bind]').forEach(function(el){
    try {
      var k = el.getAttribute('data-bind');
      if (!(k in store.target)) return;
      if (!el.__gestuBound) {
        el.__gestuBound = true;
        el.addEventListener(el.tagName === 'SELECT' || el.type === 'checkbox' || el.type === 'radio' ? 'change' : 'input', function(){
          if (el.type === 'radio' && !el.checked) return;
          store.proxy[k] = coerce(el);
        });
      }
      if (el.type === 'checkbox') {
        el.checked = !!store.target[k];
      } else if (el.type === 'radio') {
        el.checked = (el.value === String(store.target[k]));
      } else {
        if (document.activeElement === el && el.type !== 'range') return;
        if (String(el.value) !== String(store.target[k])) el.value = store.target[k];
      }
    } catch (e) { showError(e); }
  });
  G.qa('[data-text]').forEach(function(el){
    try {
      var k = el.getAttribute('data-text');
      if (!(k in store.target)) return;
      var full = formatBoundText(
        store.target[k],
        el.getAttribute('data-format'),
        el.getAttribute('data-prefix'),
        el.getAttribute('data-suffix')
      );
      if (el.textContent !== full) el.textContent = full;
    } catch (e) { showError(e); }
  });
}
G.state = function(initial, render){
  var store = { target: Object.assign({}, initial || {}), scheduled: false, flushing: false, proxy: null };
  function flush(){
    store.scheduled = false;
    if (store.flushing) return;
    store.flushing = true;
    try {
      if (render) render(store.proxy);
    } catch (e) {
      showError(e);
    }
    try {
      syncBindings(store);
    } catch (e) {
      showError(e);
    } finally {
      store.flushing = false;
    }
    measure();
  }
  store.proxy = new Proxy(store.target, {
    set: function(o, k, v){
      if (o[k] === v) return true;
      o[k] = v;
      // Never re-queue microtasks while flush() is running (and never re-trigger on fresh
      // object/array assignments like `s.rows = [...]` inside render(s)).
      if (store.flushing) return true;
      if (!store.scheduled) { store.scheduled = true; Promise.resolve().then(flush); }
      return true;
    }
  });
  stores.push(store);
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', flush); else Promise.resolve().then(flush);
  return store.proxy;
};

/* ---------- 4. charts ---------- */
var reduceMotion = false;
try { reduceMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches; } catch (e) {}
var THEME_VARS = {
  '--g-surface': THEME.surface,
  '--g-surface-2': THEME.surface2,
  '--g-ink': THEME.ink,
  '--g-ink-2': THEME.ink2,
  '--g-ink-3': THEME.ink3,
  '--g-line': THEME.line,
  '--g-gold': THEME.gold,
  '--g-on-gold': THEME.onGold,
  '--g-frost': THEME.frost,
  '--g-sage': THEME.sage,
  '--g-coral': THEME.coral,
  '--g-violet': THEME.violet
};
function resolveColor(color, fallback, depth){
  if (typeof color !== 'string') return fallback || color;
  var s = color.trim();
  if (!s) return fallback || s;
  if ((depth || 0) < 4 && s.indexOf('var(') === 0 && s.charAt(s.length - 1) === ')') {
    var inner = s.slice(4, -1);
    var comma = inner.indexOf(',');
    var varName = (comma >= 0 ? inner.slice(0, comma) : inner).trim();
    var varFallback = comma >= 0 ? inner.slice(comma + 1).trim() : '';
    var resolved = '';
    if (varName in THEME_VARS && THEME_VARS[varName]) {
      resolved = THEME_VARS[varName];
    } else if (window.getComputedStyle && document.documentElement) {
      try { resolved = getComputedStyle(document.documentElement).getPropertyValue(varName).trim(); } catch (e) {}
    }
    if (resolved) return resolveColor(resolved, fallback, (depth || 0) + 1);
    if (varFallback) return resolveColor(varFallback, fallback, (depth || 0) + 1);
    return fallback || THEME.gold;
  }
  return s;
}
function springEase(t){
  if (t >= 1) return 1;
  var z = 0.62, w = 11.5, wd = w * Math.sqrt(1 - z * z);
  return 1 - Math.exp(-z * w * t) * (Math.cos(wd * t) + (z * w / wd) * Math.sin(wd * t));
}
function pick(v, i, fallback){ if (Array.isArray(v)) return v[i % v.length] || fallback; return v || fallback; }
function alpha(color, a){
  color = resolveColor(color, '');
  if (!color || typeof color !== 'string') return color;
  if (color.charAt(0) === '#') {
    if (color.length === 4) {
      var r3 = parseInt(color.charAt(1), 16) * 17;
      var g3 = parseInt(color.charAt(2), 16) * 17;
      var b3 = parseInt(color.charAt(3), 16) * 17;
      if (!isNaN(r3) && !isNaN(g3) && !isNaN(b3)) return 'rgba(' + r3 + ',' + g3 + ',' + b3 + ',' + a + ')';
    } else if (color.length === 7) {
      var n = parseInt(color.slice(1), 16);
      if (!isNaN(n)) return 'rgba(' + ((n >> 16) & 255) + ',' + ((n >> 8) & 255) + ',' + (n & 255) + ',' + a + ')';
    } else if (color.length === 9) {
      var n8 = parseInt(color.slice(1, 7), 16);
      var a8 = parseInt(color.slice(7, 9), 16);
      if (!isNaN(n8) && !isNaN(a8)) return 'rgba(' + ((n8 >> 16) & 255) + ',' + ((n8 >> 8) & 255) + ',' + (n8 & 255) + ',' + (a * (a8 / 255)) + ')';
    }
  }
  var m = /^rgba?\(\s*([\d.]+)\s*[,\s]\s*([\d.]+)\s*[,\s]\s*([\d.]+)(?:\s*[,\/]\s*([\d.]+%?))?\s*\)$/i.exec(color);
  if (m) {
    return 'rgba(' + Math.round(parseFloat(m[1])) + ',' + Math.round(parseFloat(m[2])) + ',' + Math.round(parseFloat(m[3])) + ',' + a + ')';
  }
  return color;
}
function niceStep(range, count){
  var raw = range / Math.max(1, count), mag = Math.pow(10, Math.floor(Math.log10(raw || 1))), r = raw / mag;
  return (r <= 1 ? 1 : r <= 2 ? 2 : r <= 2.5 ? 2.5 : r <= 5 ? 5 : 10) * mag;
}
function isRadial(type){ return type === 'pie' || type === 'doughnut' || type === 'polarArea'; }
function toNum(v){ return (v == null || v === '') ? NaN : Number(v); }
function pointsOf(ds, type){
  return (ds.data || []).map(function(p, i){
    if (p == null) return { x: i, y: NaN };
    if (typeof p === 'object') return { x: toNum(p.x), y: toNum(p.y), r: p.r };
    return { x: i, y: toNum(p) };
  });
}
function Chart(target, config){
  if (!(this instanceof Chart)) return new Chart(target, config);
  var el = target;
  if (typeof el === 'string') el = document.getElementById(el) || document.querySelector(el);
  if (el && el.canvas) el = el.canvas;
  if (!el) throw new Error('Chart: no canvas found');
  if (el.tagName !== 'CANVAS') { var c = document.createElement('canvas'); el.appendChild(c); el = c; }
  if (el.__gestuChart && typeof el.__gestuChart.destroy === 'function') {
    el.__gestuChart.destroy();
  }
  el.__gestuChart = this;
  this.canvas = el;
  this.ctx = el.getContext('2d');
  this.config = config || {};
  this.config.type = this.config.type || 'line';
  this.data = this.config.data = this.config.data || { labels: [], datasets: [] };
  this.options = this.config.options = this.config.options || {};
  this._shown = null;
  this._hover = -1;
  this._raf = 0;
  el.style.width = '100%';
  if (!el.style.height) el.style.height = (el.getAttribute('height') && !el.getAttribute('data-auto')) ? el.getAttribute('height') + 'px' : (isRadial(this.config.type) ? '230px' : '250px');
  el.style.touchAction = 'pan-y';
  var self = this;
  try { this._ro = new ResizeObserver(function(){ self._draw(); }); this._ro.observe(el); } catch (e) {}
  this._onHover = function(ev){
    var r = el.getBoundingClientRect();
    self._pointer = { x: ev.clientX - r.left, y: ev.clientY - r.top };
    self._draw();
  };
  this._onLeave = function(){ self._pointer = null; self._draw(); };
  el.addEventListener('pointermove', this._onHover);
  el.addEventListener('pointerdown', this._onHover);
  el.addEventListener('pointerleave', this._onLeave);
  Chart.instances.push(this);
  this.update();
}
Chart.instances = [];
Chart.getChart = function(target){
  var el = typeof target === 'string' ? (document.getElementById(target) || document.querySelector(target)) : target;
  if (el && el.canvas) el = el.canvas;
  return (el && el.__gestuChart) || null;
};
Chart.register = function(){};
Chart.defaults = { color: THEME.ink3, font: { family: 'system-ui' } };
Chart.prototype.destroy = function(){
  if (this._raf) { cancelAnimationFrame(this._raf); this._raf = 0; }
  try { if (this._ro) { this._ro.disconnect(); this._ro = null; } } catch (e) {}
  if (this.canvas) {
    if (this._onHover) {
      this.canvas.removeEventListener('pointermove', this._onHover);
      this.canvas.removeEventListener('pointerdown', this._onHover);
    }
    if (this._onLeave) this.canvas.removeEventListener('pointerleave', this._onLeave);
    if (this.canvas.__gestuChart === this) this.canvas.__gestuChart = null;
  }
  var idx = Chart.instances.indexOf(this);
  if (idx >= 0) Chart.instances.splice(idx, 1);
};
Chart.prototype.resize = function(){ this._draw(); };
Chart.prototype._target = function(){
  var type = this.config.type;
  return (this.data.datasets || []).map(function(ds){ return pointsOf(ds, type); });
};
Chart.prototype.update = function(){
  var to = this._target();
  var from = this._shown || to.map(function(s){ return s.map(function(p){ return { x: p.x, y: isFinite(p.y) ? 0 : NaN, r: p.r }; }); });
  this._from = from; this._to = to; this._start = performance.now();
  var self = this;
  if (this._raf) cancelAnimationFrame(this._raf);
  var duration = reduceMotion ? 0 : 720;
  function frame(now){
    var t = duration ? Math.min(1, (now - self._start) / duration) : 1;
    var e = springEase(t);
    self._shown = self._to.map(function(s, si){
      var prev = self._from[si] || [];
      return s.map(function(p, pi){
        if (!isFinite(p.y)) return { x: p.x, y: NaN, r: p.r };
        // A point that did not exist before grows out of the old line's end, not up from zero, so
        // dragging a "years" slider extends the curve instead of spiking it.
        var lastPrev = prev.length ? prev[prev.length - 1] : null;
        var q = prev[pi] || (lastPrev && isFinite(lastPrev.y) ? { x: p.x, y: lastPrev.y } : { x: p.x, y: 0 });
        var qx = isFinite(q.x) ? q.x : p.x;
        var qy = isFinite(q.y) ? q.y : 0;
        return { x: isFinite(p.x) ? qx + (p.x - qx) * e : NaN, y: qy + (p.y - qy) * e, r: p.r };
      });
    });
    self._draw();
    if (t < 1) self._raf = requestAnimationFrame(frame); else { self._shown = self._to; self._raf = 0; self._draw(); }
  }
  this._raf = requestAnimationFrame(frame);
};
Chart.prototype._draw = function(){
  var c = this.canvas, ctx = this.ctx, dpr = window.devicePixelRatio || 1;
  var W = c.clientWidth, H = c.clientHeight;
  if (!W || !H) return;
  if (c.width !== Math.round(W * dpr) || c.height !== Math.round(H * dpr)) { c.width = Math.round(W * dpr); c.height = Math.round(H * dpr); }
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, W, H);
  var type = this.config.type, opts = this.options || {}, plugins = opts.plugins || {};
  var sets = this.data.datasets || [], shown = this._shown || this._target();
  var font = '11px system-ui,-apple-system,Roboto,sans-serif';
  var top = 6;
  var titleText = plugins.title && plugins.title.display !== false && plugins.title.text;
  if (titleText) {
    ctx.fillStyle = THEME.ink; ctx.font = '600 13px system-ui,-apple-system,Roboto,sans-serif'; ctx.textAlign = 'left'; ctx.textBaseline = 'top';
    ctx.fillText(String(titleText), 2, top); top += 22;
  }
  var colors = sets.map(function(ds, i){
    var fb = THEME.series[i % THEME.series.length];
    return resolveColor(pick(ds.borderColor, 0, null) || pick(ds.backgroundColor, 0, null) || fb, fb);
  });
  var showLegend = !(plugins.legend && plugins.legend.display === false) && (sets.length > 1 || isRadial(type));
  if (showLegend) {
    ctx.font = font; ctx.textBaseline = 'middle'; var lx = 2, ly = top + 7;
    var entries = isRadial(type) ? (this.data.labels || []).map(function(l, i){ var fb = THEME.series[i % THEME.series.length]; return { label: l, color: resolveColor(pick(sets[0] && sets[0].backgroundColor, i, fb), fb) }; })
      : sets.map(function(ds, i){ return { label: ds.label || ('Series ' + (i + 1)), color: colors[i] }; });
    entries.forEach(function(en){
      var w = ctx.measureText(String(en.label)).width + 22;
      if (lx + w > W) { lx = 2; ly += 18; }
      ctx.fillStyle = en.color; ctx.beginPath(); ctx.arc(lx + 5, ly, 4.5, 0, Math.PI * 2); ctx.fill();
      ctx.fillStyle = THEME.ink2; ctx.textAlign = 'left'; ctx.fillText(String(en.label), lx + 14, ly);
      lx += w + 6;
    });
    top = ly + 14;
  }
  if (isRadial(type)) { this._drawRadial(ctx, W, H, top, sets, shown); return; }
  var labels = this.data.labels || [];
  var scales = opts.scales || {}, ys = scales.y || {}, xs = scales.x || {};
  var lo = Infinity, hi = -Infinity, xlo = Infinity, xhi = -Infinity, n = 0;
  shown.forEach(function(s){ s.forEach(function(p){ if (isFinite(p.y)) { lo = Math.min(lo, p.y); hi = Math.max(hi, p.y); } if (isFinite(p.x)) { xlo = Math.min(xlo, p.x); xhi = Math.max(xhi, p.x); } }); n = Math.max(n, s.length); });
  var target = this._target();
  target.forEach(function(s){ s.forEach(function(p){ if (isFinite(p.y)) { lo = Math.min(lo, p.y); hi = Math.max(hi, p.y); } }); });
  if (!isFinite(lo)) { lo = 0; hi = 1; }
  if (type === 'bar' || ys.beginAtZero !== false && lo >= 0 && type !== 'scatter') lo = Math.min(lo, 0);
  if (ys.min != null) lo = ys.min; if (ys.max != null) hi = ys.max;
  if (hi === lo) hi = lo + 1;
  var step = niceStep(hi - lo, 4);
  lo = Math.floor(lo / step) * step; hi = Math.ceil(hi / step) * step;
  ctx.font = font;
  var yTicks = []; for (var v = lo; v <= hi + step / 2; v += step) yTicks.push(v);
  var yw = 0; yTicks.forEach(function(t){ yw = Math.max(yw, ctx.measureText(G.compact(t)).width); });
  var L = Math.ceil(yw) + 10, R = W - 12, T = top + 6, B = H - 22;
  if (ys.title && ys.title.text) L += 14;
  var scatter = type === 'scatter' || type === 'bubble';
  if (scatter) { if (xs.min != null) xlo = xs.min; if (xs.max != null) xhi = xs.max; if (!isFinite(xlo)) { xlo = 0; xhi = 1; } if (xhi === xlo) xhi = xlo + 1; }
  function Y(val){ return B - (val - lo) / (hi - lo) * (B - T); }
  var band = (R - L) / Math.max(1, n);
  function X(i){ return scatter ? L + (i - xlo) / (xhi - xlo) * (R - L) : (type === 'bar' ? L + band * (i + 0.5) : L + (n <= 1 ? (R - L) / 2 : (R - L) * i / (n - 1))); }
  ctx.strokeStyle = alpha(THEME.line, 1) ; ctx.lineWidth = 1; ctx.fillStyle = THEME.ink3; ctx.textAlign = 'right'; ctx.textBaseline = 'middle';
  yTicks.forEach(function(t){
    var y = Math.round(Y(t)) + 0.5;
    ctx.globalAlpha = 0.55; ctx.beginPath(); ctx.moveTo(L, y); ctx.lineTo(R, y); ctx.stroke(); ctx.globalAlpha = 1;
    ctx.fillText(G.compact(t), L - 6, y);
  });
  ctx.textAlign = 'center'; ctx.textBaseline = 'top';
  if (scatter) {
    var xstep = niceStep(xhi - xlo, 5);
    for (var xv = Math.ceil(xlo / xstep) * xstep; xv <= xhi; xv += xstep) ctx.fillText(G.compact(xv), X(xv), B + 6);
  } else {
    var every = Math.max(1, Math.ceil(n / Math.max(1, Math.floor((R - L) / 46))));
    for (var i = 0; i < n; i += every) ctx.fillText(String(labels[i] != null ? labels[i] : i + 1), X(i), B + 6);
  }
  var hoverIndex = -1;
  if (this._pointer && this._pointer.x >= L && this._pointer.x <= R && n > 0) {
    hoverIndex = scatter ? -1 : (type === 'bar' ? Math.floor((this._pointer.x - L) / band) : Math.round((this._pointer.x - L) / ((R - L) / Math.max(1, n - 1))));
    hoverIndex = Math.max(0, Math.min(n - 1, hoverIndex));
  }
  // Series are clipped to the plot area: the spring overshoots on purpose, and an overshoot that
  // drew past the axes read as the chart spilling out of its card.
  ctx.save();
  ctx.beginPath(); ctx.rect(L - 5, T - 5, R - L + 10, B - T + 5); ctx.clip();
  shown.forEach(function(s, si){
    var ds = sets[si] || {}, col = colors[si];
    var dsType = ds.type || type;
    if (dsType === 'bar') {
      var groups = sets.filter(function(d){ return (d.type || type) === 'bar'; }).length || 1;
      var gi = sets.slice(0, si).filter(function(d){ return (d.type || type) === 'bar'; }).length;
      var bw = Math.max(2, band * 0.72 / groups);
      s.forEach(function(p, pi){
        if (!isFinite(p.y)) return;
        var x = L + band * pi + band * 0.14 + bw * gi, y0 = Y(Math.max(lo, Math.min(0, hi))), y1 = Y(p.y);
        var fill = resolveColor(pick(ds.backgroundColor, pi, col), col);
        var g = ctx.createLinearGradient(0, Math.min(y0, y1), 0, Math.max(y0, y1));
        g.addColorStop(0, fill); g.addColorStop(1, alpha(fill, 0.55));
        ctx.fillStyle = g; ctx.globalAlpha = hoverIndex === -1 || hoverIndex === pi ? 1 : 0.55;
        var r = Math.min(7, bw / 2), h = y0 - y1, yy = Math.min(y0, y1), hh = Math.abs(h);
        ctx.beginPath();
        if (ctx.roundRect) ctx.roundRect(x, yy, bw, Math.max(0.5, hh), h >= 0 ? [r, r, 2, 2] : [2, 2, r, r]); else ctx.rect(x, yy, bw, hh);
        ctx.fill(); ctx.globalAlpha = 1;
      });
    } else if (scatter) {
      ctx.fillStyle = alpha(col, 0.75);
      s.forEach(function(p){
        if (!isFinite(p.x) || !isFinite(p.y)) return;
        ctx.beginPath(); ctx.arc(X(p.x), Y(p.y), p.r || 4.5, 0, Math.PI * 2); ctx.fill();
      });
    } else {
      var segs = [], cur = [];
      s.forEach(function(p, pi){
        if (isFinite(p.y)) cur.push([X(pi), Y(p.y), pi]);
        else if (cur.length) { segs.push(cur); cur = []; }
      });
      if (cur.length) segs.push(cur);
      if (!segs.length) return;
      var tension = ds.tension != null ? ds.tension : 0.35;
      function traceSeg(pts){
        ctx.moveTo(pts[0][0], pts[0][1]);
        for (var k = 1; k < pts.length; k++) {
          var p0 = pts[k - 2] || pts[k - 1], p1 = pts[k - 1], p2 = pts[k], p3 = pts[k + 1] || p2;
          ctx.bezierCurveTo(p1[0] + (p2[0] - p0[0]) * tension / 2, p1[1] + (p2[1] - p0[1]) * tension / 2, p2[0] - (p3[0] - p1[0]) * tension / 2, p2[1] - (p3[1] - p1[1]) * tension / 2, p2[0], p2[1]);
        }
      }
      var totalFinite = segs.reduce(function(acc, seg){ return acc + seg.length; }, 0);
      var pr = ds.pointRadius != null ? ds.pointRadius : (totalFinite <= 24 ? 3 : 0);
      segs.forEach(function(pts){
        if ((ds.fill || type === 'area') && pts.length >= 2) {
          var grad = ctx.createLinearGradient(0, T, 0, B);
          grad.addColorStop(0, alpha(col, 0.32)); grad.addColorStop(1, alpha(col, 0));
          ctx.beginPath(); traceSeg(pts); ctx.lineTo(pts[pts.length - 1][0], B); ctx.lineTo(pts[0][0], B); ctx.closePath(); ctx.fillStyle = grad; ctx.fill();
        }
        if (pts.length >= 2) {
          ctx.beginPath(); traceSeg(pts); ctx.strokeStyle = col; ctx.lineWidth = ds.borderWidth || 2.5; ctx.lineJoin = 'round'; ctx.lineCap = 'round';
          if (ds.borderDash) ctx.setLineDash(ds.borderDash);
          ctx.stroke(); ctx.setLineDash([]);
        }
        pts.forEach(function(p){
          var pi = p[2];
          var baseR = pts.length === 1 ? Math.max(pr, 3) : pr;
          var r = pi === hoverIndex ? Math.max(baseR, 3) + 2 : baseR;
          if (r <= 0) return;
          ctx.beginPath(); ctx.arc(p[0], p[1], r, 0, Math.PI * 2); ctx.fillStyle = THEME.surface; ctx.fill(); ctx.lineWidth = 2; ctx.strokeStyle = col; ctx.stroke();
        });
      });
    }
  });
  ctx.restore();
  if (hoverIndex >= 0 && !(plugins.tooltip && plugins.tooltip.enabled === false)) {
    var hx = X(hoverIndex);
    ctx.strokeStyle = alpha(THEME.ink3, 0.6); ctx.setLineDash([3, 3]); ctx.beginPath(); ctx.moveTo(hx, T); ctx.lineTo(hx, B); ctx.stroke(); ctx.setLineDash([]);
    var lines = [String(labels[hoverIndex] != null ? labels[hoverIndex] : hoverIndex + 1)];
    var lineColors = [null];
    shown.forEach(function(s, si){
      var p = target[si] && target[si][hoverIndex];
      if (p && isFinite(p.y)) {
        lines.push((sets[si].label ? sets[si].label + ': ' : '') + G.format(p.y));
        lineColors.push(colors[si]);
      }
    });
    if (lines.length > 1) {
      ctx.font = font; var tw = 0; lines.forEach(function(l){ tw = Math.max(tw, ctx.measureText(l).width); });
      var bw2 = tw + 18, bh = lines.length * 16 + 10, bx = Math.min(Math.max(L, hx + 10), R - bw2), by = T + 4;
      if (hx + 10 + bw2 > R) bx = Math.max(L, hx - 10 - bw2);
      ctx.fillStyle = alpha(THEME.surface2, 0.96); ctx.strokeStyle = THEME.line;
      ctx.beginPath(); if (ctx.roundRect) ctx.roundRect(bx, by, bw2, bh, 10); else ctx.rect(bx, by, bw2, bh); ctx.fill(); ctx.stroke();
      ctx.textAlign = 'left'; ctx.textBaseline = 'top';
      lines.forEach(function(l, li){
        if (li > 0) { ctx.fillStyle = lineColors[li]; ctx.beginPath(); ctx.arc(bx + 9, by + 5 + li * 16 + 7, 3.5, 0, Math.PI * 2); ctx.fill(); }
        ctx.fillStyle = li === 0 ? THEME.ink : THEME.ink2; ctx.font = (li === 0 ? '600 ' : '') + font;
        ctx.fillText(l, bx + (li > 0 ? 17 : 9), by + 5 + li * 16);
      });
    }
  }
};
Chart.prototype._drawRadial = function(ctx, W, H, top, sets, shown){
  var ds = sets[0] || {}, vals = (shown[0] || []).map(function(p){ return isFinite(p.y) ? Math.max(0, p.y) : 0; });
  var total = vals.reduce(function(a, b){ return a + b; }, 0) || 1;
  var cx = W / 2, cy = top + (H - top) / 2, R = Math.max(10, Math.min(W, H - top) / 2 - 6);
  var inner = this.config.type === 'doughnut' ? R * (ds.cutout ? parseFloat(ds.cutout) / 100 : 0.6) : 0;
  var a = -Math.PI / 2, gap = vals.length > 1 ? 0.025 : 0;
  var hov = -1, pt = this._pointer;
  if (pt) { var dx = pt.x - cx, dy = pt.y - cy, d = Math.sqrt(dx * dx + dy * dy); if (d <= R && d >= inner) { var ang = Math.atan2(dy, dx) + Math.PI / 2; if (ang < 0) ang += Math.PI * 2; var acc = 0; for (var k = 0; k < vals.length; k++) { acc += vals[k] / total * Math.PI * 2; if (ang <= acc) { hov = k; break; } } } }
  vals.forEach(function(v, i){
    var sweep = v / total * Math.PI * 2;
    var fb = THEME.series[i % THEME.series.length];
    var col = resolveColor(pick(ds.backgroundColor, i, fb), fb);
    var grow = i === hov ? 5 : 0;
    ctx.beginPath(); ctx.arc(cx, cy, R + grow, a + gap, a + sweep - gap);
    if (inner) ctx.arc(cx, cy, inner, a + sweep - gap, a + gap, true); else ctx.lineTo(cx, cy);
    ctx.closePath(); ctx.fillStyle = col; ctx.globalAlpha = hov === -1 || hov === i ? 1 : 0.6; ctx.fill(); ctx.globalAlpha = 1;
    a += sweep;
  });
  if (inner) {
    var labels = this.data.labels || [];
    var focus = hov >= 0 ? hov : -1;
    ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
    ctx.fillStyle = THEME.ink; ctx.font = '700 18px system-ui,-apple-system,Roboto,sans-serif';
    ctx.fillText(focus >= 0 ? Math.round(vals[focus] / total * 100) + '%' : G.compact(total), cx, cy - 6);
    ctx.fillStyle = THEME.ink3; ctx.font = '11px system-ui,-apple-system,Roboto,sans-serif';
    ctx.fillText(focus >= 0 ? String(labels[focus]) : 'total', cx, cy + 13);
  }
};
window.Chart = Chart;
G.chart = function(target, config){ return new Chart(target, config); };
})();
