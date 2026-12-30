/* Rave browser shell logic. Runs as the embedded chrome UI; all data comes from Rust via
   window.rave.onState / window.rave.event, and commands go back through window.ipc. */
(function () {
  'use strict';

  var $ = function (id) { return document.getElementById(id); };
  var S = null;
  var activeKey = '';
  var viewName = null;
  var viewSig = null;

  // Omnibox / suggestions state.
  var omniFocused = false;
  var omniDirty = false;
  var omniSeq = 0;
  var omniFocusAt = 0;
  var suggItems = [];
  var suggSel = -1;

  // History view state (paged, searchable).
  var hist = { q: '', items: [], total: 0, seq: 0, loading: false, loaded: false, timer: 0 };

  // Passwords view: only currently revealed secrets, cleared when leaving the view.
  var revealed = {};

  var modal = null;
  var booted = false;
  var bound = false;
  var overlayRaf = 0;
  var lastOverlayPayload = '';
  var sysDark = false;

  var VIEW_RENDER = {};
  var VIEW_SIG = {};

  // ------------------------------------------------------------------ basics

  function send(obj) {
    try {
      if (window.ipc && window.ipc.postMessage) {
        window.ipc.postMessage(JSON.stringify(obj));
        return true;
      }
    } catch (_) {}
    return false;
  }
  function cmd(c) { send({ cmd: c }); }
  function cmdArgs(c, extra) {
    var o = { cmd: c };
    if (extra) for (var k in extra) if (Object.prototype.hasOwnProperty.call(extra, k)) o[k] = extra[k];
    send(o);
  }

  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return c === '&' ? '&amp;' : c === '<' ? '&lt;' : c === '>' ? '&gt;' : c === '"' ? '&quot;' : '&#39;';
    });
  }

  function ic(name, cls) {
    return '<svg class="ic' + (cls ? ' ' + cls : '') + '" aria-hidden="true"><use href="#' + name + '"/></svg>';
  }

  function clamp(v, lo, hi) { return Math.max(lo, Math.min(hi, v)); }

  function hue(v) {
    v = Number(v);
    if (!isFinite(v)) v = 262;
    return ((Math.round(v) % 360) + 360) % 360;
  }

  function hashStr(s) {
    s = String(s || '');
    var h = 2166136261 >>> 0;
    for (var i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, 16777619) >>> 0;
    }
    return h >>> 0;
  }
  function hueOf(url) { return hashStr(url) % 360; }

  function letterOf(title, url) {
    var text = (title && String(title).trim()) ? String(title) : String(url || '');
    for (var ch of text) {
      try { if (/[\p{L}\p{N}]/u.test(ch)) return ch.toUpperCase(); } catch (_) { if (/[A-Za-z0-9]/.test(ch)) return ch.toUpperCase(); }
    }
    return 'R';
  }

  function hostOf(url) {
    try { return new URL(String(url || '')).hostname.replace(/^www\./, ''); } catch (_) { return ''; }
  }

  function faviconUrl(url) {
    if (S && S.settings && S.settings.flags && S.settings.flags.favicon_service === false) return '';
    var h = hostOf(url);
    if (!h || /^(localhost|127\.|0\.0\.0\.0|\[)/.test(h)) return '';
    return 'https://icons.duckduckgo.com/ip3/' + encodeURIComponent(h) + '.ico';
  }

  function fav(letter, h, cls, url) {
    var l = String(letter || 'R').trim().slice(0, 1).toUpperCase() || 'R';
    var icon = faviconUrl(url);
    return '<span class="fav' + (cls ? ' ' + cls : '') + '" style="--hue:' + hue(h) + '" aria-hidden="true">' +
      '<span class="fav-letter">' + esc(l) + '</span>' +
      (icon ? '<img class="fav-img" src="' + esc(icon) + '" alt="" loading="lazy" decoding="async" draggable="false">' : '') +
      '</span>';
  }

  function prettyUrl(url) {
    try {
      var u = new URL(url);
      if (u.protocol !== 'http:' && u.protocol !== 'https:') return String(url || '');
      var host = u.hostname.replace(/^www\./, '');
      var path = u.pathname && u.pathname !== '/' ? decodeURI(u.pathname) : '';
      var query = u.search || '';
      var s = host + path + query;
      return s.length > 84 ? s.slice(0, 83) + '\u2026' : s;
    } catch (_) { return String(url || ''); }
  }

  function shortPath(p) {
    p = String(p || '');
    return p.length > 78 ? '\u2026' + p.slice(p.length - 77) : p;
  }

  var ENGINES = [
    ['brave', 'Brave Search'], ['google', 'Google'], ['duckduckgo', 'DuckDuckGo'],
    ['bing', 'Bing'], ['startpage', 'Startpage'], ['ecosia', 'Ecosia'], ['exa', 'Exa']
  ];
  var DEFAULT_ENGINE = 'brave';
  function allEngines() {
    var out = ENGINES.slice();
    var cs = (S && S.settings && S.settings.custom_engines) || [];
    for (var i = 0; i < cs.length; i++) out.push([cs[i].id, cs[i].name || cs[i].id]);
    return out;
  }
  function engineLabel(id) {
    var list = allEngines();
    for (var i = 0; i < list.length; i++) if (list[i][0] === id) return list[i][1];
    return 'Brave Search';
  }

  function kindLabel(k) {
    switch (k) {
      case 'search': return 'Search';
      case 'bookmark': return 'Bookmark';
      case 'history': return 'History';
      case 'internal': return 'Rave';
      case 'url': return 'Link';
      default: return String(k || '');
    }
  }

  function displayUrl(st) {
    if (!st) return '';
    if (!st.is_web && (st.view === 'newtab' || !st.view)) return '';
    return st.active_url || '';
  }

  function pad2(n) { return n < 10 ? '0' + n : '' + n; }

  function dayStart(d) { return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(); }

  function fmtClock(d) {
    try { return d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }); }
    catch (_) { return pad2(d.getHours()) + ':' + pad2(d.getMinutes()); }
  }

  function fmtWhen(unix) {
    unix = Number(unix);
    if (!unix || unix <= 0) return 'Unknown time';
    var d = new Date(unix * 1000);
    if (isNaN(d.getTime())) return 'Unknown time';
    var now = new Date();
    var diff = Math.round((dayStart(now) - dayStart(d)) / 86400000);
    var clock = fmtClock(d);
    if (diff === 0) return 'Today, ' + clock;
    if (diff === 1) return 'Yesterday, ' + clock;
    if (diff > 1 && diff < 7) {
      try { return d.toLocaleDateString([], { weekday: 'short' }) + ', ' + clock; } catch (_) {}
    }
    try {
      var sameYear = d.getFullYear() === now.getFullYear();
      var date = d.toLocaleDateString([], sameYear ? { month: 'short', day: 'numeric' } : { year: 'numeric', month: 'short', day: 'numeric' });
      return date + ', ' + clock;
    } catch (_) { return d.toDateString(); }
  }

  function fmtFull(unix) {
    unix = Number(unix);
    if (!unix || unix <= 0) return 'Unknown date';
    var d = new Date(unix * 1000);
    if (isNaN(d.getTime())) return 'Unknown date';
    try { return d.toLocaleString([], { year: 'numeric', month: 'long', day: 'numeric', hour: 'numeric', minute: '2-digit' }); }
    catch (_) { return d.toString(); }
  }

  function visitsLabel(n) {
    n = Number(n) || 0;
    if (n <= 0) return '';
    return n === 1 ? '1 visit' : n.toLocaleString() + ' visits';
  }

  function migStats(r) {
    var c = (r && r.counts) || {};
    var out = [];
    function tag(n, one, many, cls) {
      n = Number(n) || 0;
      if (n > 0) out.push('<span class="tag ' + (cls || '') + '">' + n.toLocaleString() + ' ' + (n === 1 ? one : many) + '</span>');
    }
    tag(c.bookmarks, 'bookmark', 'bookmarks');
    tag(c.history, 'history entry', 'history entries');
    tag(c.logins, 'saved login', 'saved logins');
    if (c.logins_failed) out.push('<span class="tag err">' + Number(c.logins_failed).toLocaleString() + ' logins unreadable</span>');
    tag(c.cookies, 'cookie', 'cookies');
    if (c.cookies_pending) out.push('<span class="tag warn">Cookies skipped \· close Brave and import again</span>');
    if (c.cookies_failed) out.push('<span class="tag warn">' + Number(c.cookies_failed).toLocaleString() + ' cookies failed</span>');
    tag(c.autofill_entries, 'address', 'addresses');
    tag(c.search_engines, 'search engine', 'search engines');
    if (!out.length) out.push('<span class="tag muted">Nothing new to copy</span>');
    return out.join('');
  }

  // ------------------------------------------------------------------ overlays

  function reportOverlaysNow() {
    var rects = [];
    var nodes = document.querySelectorAll('[data-overlay="1"]');
    for (var i = 0; i < nodes.length; i++) {
      var el = nodes[i];
      if (el.hidden) continue;
      var r = el.getBoundingClientRect();
      if (r.width < 1 || r.height < 1) continue;
      var pad = 10;
      var l = clamp(r.left - pad, 0, window.innerWidth);
      var t = clamp(r.top - pad, 0, window.innerHeight);
      var rr = clamp(r.right + pad, 0, window.innerWidth);
      var b = clamp(r.bottom + pad, 0, window.innerHeight);
      if (rr - l < 1 || b - t < 1) continue;
      rects.push({
        left: Math.round(l * 10) / 10, top: Math.round(t * 10) / 10,
        right: Math.round(rr * 10) / 10, bottom: Math.round(b * 10) / 10
      });
      if (rects.length >= 12) break;
    }
    var payload = JSON.stringify(rects);
    if (payload === lastOverlayPayload) return;
    lastOverlayPayload = payload;
    send({ cmd: 'overlay', rects: rects });
  }

  function scheduleOverlayReport() {
    if (overlayRaf) return;
    overlayRaf = requestAnimationFrame(function () {
      overlayRaf = 0;
      reportOverlaysNow();
    });
  }

  // ------------------------------------------------------------------ theme

  function applyTheme() {
    if (!S) return;
    var pref = S.settings.theme || 'system';
    var resolved = pref === 'dark' || (pref === 'system' && sysDark) ? 'dark' : 'light';
    document.body.setAttribute('data-theme', resolved);
  }

  // ------------------------------------------------------------------ tabs

  function renderTabs() {
    var host = $('tabs');
    if (!host || !S) return;
    var html = '';
    for (var i = 0; i < S.tabs.length; i++) {
      var t = S.tabs[i];
      var lead = t.loading ? '<span class="tab-spin"></span>' : fav(t.letter, t.hue, 'tab-fav', t.url);
      var tip = t.title + (t.url ? '\n' + t.url : '') + (t.sleeping ? '\nSleeping \u00b7 click to reload' : '');
      html += '<div class="tab' + (t.active ? ' active' : '') + (t.incognito ? ' incognito' : '') + (t.sleeping ? ' sleeping' : '') + '" role="tab" aria-selected="' + (t.active ? 'true' : 'false') + '" data-tab-id="' + t.id + '" title="' + esc(tip) + '">' +
        lead +
        '<span class="tab-title">' + esc(t.title || 'New Tab') + '</span>' +
        (t.incognito ? '<span class="tab-incog" aria-label="Private tab">' + ic('i-incog', 'ic-xs') + '</span>' : '') +
        '<button class="tab-close" type="button" data-action="tab-close" data-id="' + t.id + '" title="Close tab (Ctrl+W)" aria-label="Close tab">' + ic('i-close', 'ic-xs') + '</button>' +
        '</div>';
    }
    host.innerHTML = html;
    var act = host.querySelector('.tab.active');
    if (act) {
      var hr = host.getBoundingClientRect();
      var ar = act.getBoundingClientRect();
      if (ar.left < hr.left) host.scrollLeft += ar.left - hr.left - 4;
      else if (ar.right > hr.right) host.scrollLeft += ar.right - hr.right + 4;
    }
  }

  function renderBookmarksBar() {
    var host = $('bm-items');
    if (!host || !S) return;
    var bms = S.bar_bookmarks || [];
    if (!bms.length) {
      host.innerHTML = '<span class="bm-empty">Bookmarks you add to the bar appear here</span>';
      return;
    }
    host.innerHTML = bms.map(function (b) {
      return '<button class="bm-chip" type="button" data-action="open-url" data-url="' + esc(b.url) + '" title="' + esc((b.title || b.url) + '\n' + b.url) + '">' +
        fav(letterOf(b.title, b.url), hueOf(b.url), '', b.url) +
        '<span class="bm-label">' + esc(b.title || b.url) + '</span></button>';
    }).join('');
  }

  // ------------------------------------------------------------------ toolbar

  // 3 second "Press Esc to exit full screen" hint for internal pages in F11 full screen.
  var fsHintEl = null, fsHintTimer = 0, fsHintFade = 0, lastFsShown = false;
  function hideFsHintChrome() {
    if (fsHintTimer) { clearTimeout(fsHintTimer); fsHintTimer = 0; }
    if (fsHintFade) { clearTimeout(fsHintFade); fsHintFade = 0; }
    if (fsHintEl && fsHintEl.parentNode) fsHintEl.parentNode.removeChild(fsHintEl);
    fsHintEl = null;
  }
  function showFsHintChrome() {
    hideFsHintChrome();
    if (!document.body) return;
    var el = document.createElement('div');
    el.id = 'fs-hint';
    el.setAttribute('aria-hidden', 'true');
    el.style.cssText = 'position:fixed;top:14px;left:50%;transform:translate(-50%,0);z-index:2147483647;display:flex;align-items:center;gap:10px;padding:9px 16px 9px 10px;border-radius:999px;background:rgba(20,21,30,.92);color:#f2f3fa;font:13px/1.2 "Segoe UI",system-ui,sans-serif;box-shadow:0 10px 30px rgba(0,0,0,.35),0 2px 6px rgba(0,0,0,.25);border:1px solid rgba(255,255,255,.12);pointer-events:none;opacity:0;transition:opacity .25s ease,transform .25s ease;white-space:nowrap;box-sizing:border-box;';
    var key = document.createElement('span');
    key.textContent = 'Esc';
    key.style.cssText = 'display:inline-flex;align-items:center;justify-content:center;min-width:34px;height:24px;padding:0 8px;border-radius:6px;background:rgba(255,255,255,.14);border:1px solid rgba(255,255,255,.22);font-weight:600;font-size:12px;box-sizing:border-box;';
    var txt = document.createElement('span');
    txt.textContent = 'Press Esc to exit full screen';
    el.appendChild(key);
    el.appendChild(txt);
    document.body.appendChild(el);
    fsHintEl = el;
    requestAnimationFrame(function () { el.style.opacity = '1'; });
    fsHintTimer = setTimeout(function () {
      fsHintTimer = 0;
      el.style.opacity = '0';
      el.style.transform = 'translate(-50%,-6px)';
      fsHintFade = setTimeout(function () { fsHintFade = 0; hideFsHintChrome(); }, 300);
    }, 3000);
  }

  function syncToolbar() {
    if (!S) return;
    $('btn-back').disabled = !S.can_back;
    $('btn-forward').disabled = !S.can_forward;
    var reload = $('btn-reload');
    reload.title = S.loading ? 'Loading\u2026' : 'Reload (Ctrl+R)';
    reload.classList.toggle('active', !!S.loading);
    var star = $('ombi-star');
    var isBm = !!S.is_web && (S.bookmarks || []).some(function (b) { return b.url === S.active_url; });
    star.classList.toggle('on', isBm);
    star.disabled = !S.is_web;
    $('star-use').setAttribute('href', isBm ? '#i-star-fill' : '#i-star');
    var shOn = !!S.settings.shields_enabled;
    var shBtn = $('site-shield');
    shBtn.classList.toggle('on', shOn);
    shBtn.classList.toggle('off', !shOn);
    shBtn.title = shOn ? 'Rave Shields are on' : 'Rave Shields are off';
    $('shield-use').setAttribute('href', shOn ? '#i-shield' : '#i-shield-off');
    var abBtn = $('btn-adblock');
    if (abBtn) {
      var abGlobal = shOn && !!S.settings.adblock_enabled;
      var abHost = S.current_host || '';
      var abSiteOff = !!(S.is_web && abHost && S.adblock_site_on === false);
      abBtn.classList.toggle('on', abGlobal && !abSiteOff);
      abBtn.classList.toggle('off', !abGlobal || abSiteOff);
      abBtn.title = !abGlobal ? 'Ad blocker is off' : (abSiteOff ? 'Ad blocker is off on ' + abHost : (abHost ? 'Ad blocker is on for ' + abHost : 'Ad blocker is on'));
      $('ab-btn-use').setAttribute('href', (abGlobal && !abSiteOff) ? '#i-shield' : '#i-shield-off');
    }
    $('incog-chip').hidden = !S.active_incognito;
    var fs = !!S.is_fullscreen;
    if (fs !== lastFsShown) {
      lastFsShown = fs;
      if (fs) showFsHintChrome(); else hideFsHintChrome();
    }
    var max = !!S.is_maximized;
    $('win-max-use').setAttribute('href', (max || fs) ? '#i-restore' : '#i-max');
    $('win-max').title = max ? 'Restore' : 'Maximize';
    $('mi-fullscreen-label').textContent = fs ? 'Exit full screen' : 'Full screen';
  }

  // ------------------------------------------------------------------ omnibox

  function updateOmniPlaceholder() {
    var inp = $('omnibox-input');
    if (!inp || !S) return;
    inp.placeholder = 'Search with ' + engineLabel(S.settings.search_engine) + ' or enter address';
  }

  function syncOmnibox() {
    var inp = $('omnibox-input');
    if (!inp || !S) return;
    var target = displayUrl(S);
    if (!omniFocused || !omniDirty) {
      if (inp.value !== target) inp.value = target;
    }
    updateOmniPlaceholder();
  }

  function hideSuggestions() {
    var box = $('suggestions');
    if (!box) return;
    var wasOpen = !box.hidden;
    box.hidden = true;
    box.innerHTML = '';
    suggItems = [];
    suggSel = -1;
    omniSeq++;
    if (wasOpen) scheduleOverlayReport();
  }

  function renderSuggestions() {
    var box = $('suggestions');
    if (!box) return;
    if (!suggItems.length) { hideSuggestions(); return; }
    var html = '';
    for (var i = 0; i < suggItems.length; i++) {
      var it = suggItems[i];
      var title = esc(it.title || it.url || '');
      var sub = it.subtitle ? '<span class="sugg-sub">' + esc(it.subtitle) + '</span>' : '';
      html += '<button type="button" class="sugg' + (i === suggSel ? ' sel' : '') + '" role="option" aria-selected="' + (i === suggSel ? 'true' : 'false') + '" data-action="pick-suggestion" data-index="' + i + '">' +
        fav(it.letter || (it.kind === 'search' ? 'S' : 'R'), it.hue, '', it.kind === 'search' ? '' : it.url) +
        '<span class="sugg-main"><span class="sugg-title">' + title + '</span>' + sub + '</span>' +
        '<span class="sugg-kind">' + esc(kindLabel(it.kind)) + '</span></button>';
    }
    box.innerHTML = html;
    box.hidden = false;
    var sel = box.querySelector('.sugg.sel');
    if (sel && sel.scrollIntoView) { try { sel.scrollIntoView({ block: 'nearest' }); } catch (_) {} }
    scheduleOverlayReport();
  }

  function requestSuggestions(text) {
    text = String(text || '');
    if (!text.trim()) { hideSuggestions(); return; }
    var seq = ++omniSeq;
    send({ cmd: 'omnibox:suggest', text: text, seq: seq });
  }

  function openSuggestionIndex(index) {
    var it = suggItems[index];
    if (!it) return;
    finishOmnibox({ cmd: 'nav:go', url: it.url });
  }

  function finishOmnibox(payload) {
    var inp = $('omnibox-input');
    omniDirty = false;
    hideSuggestions();
    omniFocused = false;
    if (inp) inp.blur();
    send(payload);
  }

  function focusOmnibox() {
    if (modal) closeModal();
    closePopovers(true);
    hideSuggestions();
    var inp = $('omnibox-input');
    if (!inp || !S) return;
    omniFocused = true;
    omniDirty = false;
    inp.value = displayUrl(S);
    try { inp.focus({ preventScroll: true }); } catch (_) { inp.focus(); }
    inp.select();
    omniFocusAt = (window.performance && performance.now) ? performance.now() : Date.now();
  }

  // ------------------------------------------------------------------ popovers

  function closePopovers(skipSuggestions) {
    var changed = false;
    ['app-menu', 'tab-menu', 'shields-panel', 'adblock-panel', 'hist-clear-menu'].forEach(function (id) {
      var el = $(id);
      if (el && !el.hidden) { el.hidden = true; changed = true; }
    });
    if (!skipSuggestions) hideSuggestions();
    if (changed) scheduleOverlayReport();
  }

  function anyPopoverOpen() {
    var ids = ['app-menu', 'tab-menu', 'shields-panel', 'adblock-panel', 'hist-clear-menu', 'suggestions'];
    for (var i = 0; i < ids.length; i++) {
      var el = $(ids[i]);
      if (el && !el.hidden) return true;
    }
    return false;
  }

  function openAppMenu() {
    closePopovers(true);
    hideSuggestions();
    var menu = $('app-menu'), btn = $('btn-menu');
    menu.hidden = false;
    var r = btn.getBoundingClientRect();
    var w = menu.offsetWidth, h = menu.offsetHeight;
    var left = clamp(r.right - w, 8, Math.max(8, window.innerWidth - w - 8));
    var top = r.bottom + 6;
    if (top + h > window.innerHeight - 8) top = Math.max(8, window.innerHeight - h - 8);
    menu.style.left = Math.round(left) + 'px';
    menu.style.top = Math.round(top) + 'px';
    scheduleOverlayReport();
  }

  function syncShieldsPanel() {
    if (!S) return;
    var on = !!S.settings.shields_enabled;
    var adOn = !!S.settings.adblock_enabled;
    $('sh-shields-chk').checked = on;
    $('sh-adblock-chk').checked = adOn;
    $('sh-strip-chk').checked = !!S.settings.strip_tracking_params;
    $('sh-adblock-row').classList.toggle('dim', !on);
    $('sh-strip-row').classList.toggle('dim', !on);
    var lists = Number(S.adblock_lists) || 0;
    $('sh-adblock-sub').textContent = lists > 0
      ? (lists === 1 ? '1 filter list active' : lists + ' filter lists active') + ' \· Brave\u2019s ad-block engine.'
      : 'Built-in filters active \· full lists downloading.';
    $('sh-title').textContent = on ? 'Shields are on' : 'Shields are off';
    $('sh-sub').textContent = on
      ? 'Ads and trackers are blocked.'
      : 'Shields are off. Turn them on to block ads and trackers.';
    $('sh-icon-use').setAttribute('href', on ? '#i-shield' : '#i-shield-off');
    var host = '';
    try {
      if (S.is_web && S.active_url) host = new URL(S.active_url).hostname.replace(/^www\./, '');
    } catch (_) {}
    $('sh-host-line').textContent = host || (S.is_web ? '' : 'Rave pages');
  }

  function openShieldsPanel() {
    closePopovers(true);
    hideSuggestions();
    syncShieldsPanel();
    var p = $('shields-panel');
    p.hidden = false;
    var r = $('site-shield').getBoundingClientRect();
    var w = p.offsetWidth, h = p.offsetHeight;
    var left = clamp(r.left - 8, 8, Math.max(8, window.innerWidth - w - 8));
    var top = r.bottom + 8;
    if (top + h > window.innerHeight - 8) top = Math.max(8, window.innerHeight - h - 8);
    p.style.left = Math.round(left) + 'px';
    p.style.top = Math.round(top) + 'px';
    scheduleOverlayReport();
  }

  function toggleAppMenu() {
    if (!$('app-menu').hidden) { closePopovers(true); hideSuggestions(); return; }
    openAppMenu();
  }

  function toggleShieldsPanel() {
    if (!$('shields-panel').hidden) { closePopovers(true); hideSuggestions(); return; }
    openShieldsPanel();
  }

  function syncAdblockPanel() {
    if (!S) return;
    var host = S.current_host || '';
    var shieldsOn = !!S.settings.shields_enabled;
    var globalOn = !!(shieldsOn && S.settings.adblock_enabled);
    var siteOn = !!S.adblock_site_on;
    var chk = $('ab-site-chk'), gchk = $('ab-global-chk');
    if (!chk || !gchk) return;
    gchk.checked = !!S.settings.adblock_enabled;
    gchk.disabled = !shieldsOn;
    chk.disabled = !host || !globalOn;
    chk.checked = host ? (globalOn && siteOn) : false;
    $('ab-site-title').textContent = host ? 'Block ads on ' + host : 'Block ads on this site';
    $('ab-site-sub').textContent = !host ? 'Open a website to block ads on just that site.'
      : (!shieldsOn ? 'Rave Shields are off in total. Turn them on in Settings.'
      : (!S.settings.adblock_enabled ? 'The ad blocker is off everywhere. Turn it on below first.'
      : (siteOn ? 'Ad blocking is on for this site only. Turn it off to allow ads here.' : 'Ad blocking is off for this site only. Other sites stay protected.')));
    $('ab-title').textContent = !host ? 'Ad blocker' : ((globalOn && siteOn) ? 'Ad blocker is on' : 'Ad blocker is off');
    $('ab-sub').textContent = !host ? 'Ads and trackers are blocked on every site.'
      : ((globalOn && siteOn) ? 'Ads and trackers are blocked on ' + host + '.' : 'Ads are not blocked on ' + host + '.');
    $('ab-icon-use').setAttribute('href', (globalOn && (!host || siteOn)) ? '#i-shield' : '#i-shield-off');
    $('ab-host-line').textContent = host || 'Rave pages';
  }

  function openAdblockPanel() {
    closePopovers(true);
    hideSuggestions();
    syncAdblockPanel();
    var p = $('adblock-panel');
    if (!p) return;
    p.hidden = false;
    var r = $('btn-adblock').getBoundingClientRect();
    var w = p.offsetWidth, h = p.offsetHeight;
    var left = clamp(r.right - w + 6, 8, Math.max(8, window.innerWidth - w - 8));
    var top = r.bottom + 8;
    if (top + h > window.innerHeight - 8) top = Math.max(8, window.innerHeight - h - 8);
    p.style.left = Math.round(left) + 'px';
    p.style.top = Math.round(top) + 'px';
    scheduleOverlayReport();
  }

  function toggleAdblockPanel() {
    if (!$('adblock-panel').hidden) { closePopovers(true); hideSuggestions(); return; }
    openAdblockPanel();
  }

  function findTab(id) {
    if (!S) return null;
    for (var i = 0; i < S.tabs.length; i++) if (S.tabs[i].id === id) return S.tabs[i];
    return null;
  }

  function openTabMenu(tab, x, y) {
    if (!tab) return;
    closePopovers(true);
    hideSuggestions();
    var items = [];
    items.push({ action: 'tab-duplicate', id: tab.id, ic: 'i-copy', label: 'Duplicate tab' });
    if (tab.active && S.is_web) items.push({ action: 'nav-reload', ic: 'i-reload', label: 'Reload' });
    if (tab.url) items.push({ action: 'copy-text', text: tab.url, ic: 'i-copy', label: tab.internal ? 'Copy page address' : 'Copy link address' });
    items.push({ sep: true });
    items.push({ action: 'tab-close', id: tab.id, ic: 'i-close', label: 'Close tab' });
    items.push({ action: 'tab-close-others', id: tab.id, ic: 'i-xcircle', label: 'Close other tabs' });
    items.push({ sep: true });
    items.push({ action: 'tab-reopen', ic: 'i-plus', label: 'Reopen closed tab' });
    var html = '';
    for (var i = 0; i < items.length; i++) {
      var it = items[i];
      if (it.sep) { html += '<div class="menu-sep"></div>'; continue; }
      html += '<button type="button" class="menu-item" role="menuitem" data-action="' + it.action + '"' +
        (it.id != null ? ' data-id="' + it.id + '"' : '') +
        (it.text != null ? ' data-text="' + esc(it.text) + '"' : '') + '>' +
        ic(it.ic) + '<span class="mi-label">' + esc(it.label) + '</span></button>';
    }
    var menu = $('tab-menu');
    menu.innerHTML = html;
    menu.hidden = false;
    var w = menu.offsetWidth, h = menu.offsetHeight;
    var left = clamp(x, 8, Math.max(8, window.innerWidth - w - 8));
    var top = clamp(y, 8, Math.max(8, window.innerHeight - h - 8));
    menu.style.left = Math.round(left) + 'px';
    menu.style.top = Math.round(top) + 'px';
    scheduleOverlayReport();
  }

  // ------------------------------------------------------------------ toasts

  function showToast(message) {
    var box = $('toasts');
    if (!box || !message) return;
    var el = document.createElement('div');
    el.className = 'toast';
    el.setAttribute('role', 'status');
    el.innerHTML = ic('i-check') + '<span>' + esc(message) + '</span>';
    while (box.children.length >= 5) box.removeChild(box.firstChild);
    box.appendChild(el);
    var gone = false;
    function dismiss() {
      if (gone) return;
      gone = true;
      el.classList.add('out');
      setTimeout(function () {
        if (el.parentNode) el.parentNode.removeChild(el);
        scheduleOverlayReport();
      }, 200);
    }
    el.addEventListener('click', dismiss);
    setTimeout(dismiss, 3800);
    scheduleOverlayReport();
  }

  // ------------------------------------------------------------------ startup restore notice

  var startupTimer = 0;
  var STARTUP_NOTE_MS = 20000;

  function hideStartupNote() {
    if (startupTimer) { clearTimeout(startupTimer); startupTimer = 0; }
    var el = $('startup-note');
    if (el) { el.hidden = true; el.innerHTML = ''; }
    scheduleOverlayReport();
  }

  function showStartupNote(ev) {
    var el = $('startup-note');
    if (!el) return;
    var n = Number(ev.tabs) || 0;
    var label = n === 1 ? '1 tab' : n.toLocaleString() + ' tabs';
    el.innerHTML = '<div class="sn-ic">' + ic('i-history') + '</div>' +
      '<div class="sn-main"><div class="sn-title">' + (ev.can_restore ? 'Restore your tabs from last time?' : 'Your tabs from last time are back') + '</div>' +
      '<div class="sn-sub">' + (ev.can_restore ? label + ' from your last session can be reopened.' : label + ' restored from your last session.') + '</div></div>' +
      (ev.can_restore ? '<button type="button" class="btn primary sn-btn" data-action="startup-restore">Restore</button>' : '') +
      '<button type="button" class="sn-x" data-action="startup-note-close" title="Close" aria-label="Close">' + ic('i-close', 'ic-sm') + '</button>';
    el.hidden = false;
    if (startupTimer) clearTimeout(startupTimer);
    startupTimer = setTimeout(hideStartupNote, STARTUP_NOTE_MS);
    scheduleOverlayReport();
  }

  function showUpdateNote(ev) {
    var el = $('startup-note');
    if (!el) return;
    var cur = ev.current || (S && S.version) || '';
    el.innerHTML = '<div class="sn-ic">' + ic('i-download') + '</div>' +
      '<div class="sn-main"><div class="sn-title">Rave ' + esc(ev.version || '') + ' is available</div>' +
      '<div class="sn-sub">You are on Rave ' + esc(cur) + '. ' + (ev.notes ? esc(String(ev.notes).slice(0, 150)) : 'A newer version is ready to download.') + '</div></div>' +
      '<button type="button" class="btn primary sn-btn" data-action="update-download">Get update</button>' +
      '<button type="button" class="sn-x" data-action="startup-note-close" title="Close" aria-label="Close">' + ic('i-close', 'ic-sm') + '</button>';
    el.hidden = false;
    if (startupTimer) clearTimeout(startupTimer);
    startupTimer = setTimeout(hideStartupNote, STARTUP_NOTE_MS);
    scheduleOverlayReport();
  }

  // ------------------------------------------------------------------ modal

  function modalError(text) {
    var el = $('modal-error');
    if (!el) return;
    el.textContent = text || '';
    el.style.display = text ? 'block' : 'none';
  }

  function renderModal() {
    var card = $('modal-card');
    if (!card || !modal) return;
    var m = modal, html = '';
    if (m.type === 'bookmark-add' || m.type === 'bookmark-edit') {
      var folders = ['Bookmarks bar', 'Other bookmarks'];
      (S.bookmarks || []).forEach(function (b) {
        var f = (b.folder || '').trim();
        if (f && folders.indexOf(f) === -1) folders.push(f);
      });
      var opts = folders.map(function (f) { return '<option value="' + esc(f) + '"></option>'; }).join('');
      var editing = m.type === 'bookmark-edit';
      html = '<form id="modal-form" autocomplete="off" novalidate>' +
        '<h2 class="modal-title">' + (editing ? 'Edit bookmark' : 'Add bookmark') + '</h2>' +
        '<p class="modal-sub">' + (editing ? 'Update the name, address, or folder for this bookmark.' : 'Save a page to your bookmarks and choose where it lives.') + '</p>' +
        '<div class="field"><label for="bm-title">Name</label><input class="text-input" id="bm-title" name="title" type="text" value="' + esc(m.title) + '" placeholder="Optional \· we\'ll use the page title" spellcheck="false"' + (editing ? ' data-autofocus' : '') + '></div>' +
        '<div class="field"><label for="bm-url">URL</label><input class="text-input" id="bm-url" name="url" type="text" value="' + esc(m.url) + '" placeholder="https://example.com" spellcheck="false"' + (!editing ? ' data-autofocus' : '') + '></div>' +
        '<div class="field"><label for="bm-folder">Folder</label><input class="text-input" id="bm-folder" name="folder" type="text" value="' + esc(m.folder) + '" list="bm-folders" placeholder="Folder name"><datalist id="bm-folders">' + opts + '</datalist></div>' +
        '<label class="check-row"><input type="checkbox" id="bm-inbar" name="in_bar"' + (m.in_bar ? ' checked' : '') + '><span>Show on bookmarks bar</span></label>' +
        '<div class="modal-error" id="modal-error" style="display:none;color:var(--danger);font-size:12.5px;margin-top:10px"></div>' +
        '<div class="modal-actions"><button type="button" class="btn ghost" data-action="modal-close">Cancel</button><button type="submit" class="btn primary">' + (editing ? 'Save changes' : 'Save bookmark') + '</button></div></form>';
    } else if (m.type === 'password-add') {
      html = '<form id="modal-form" autocomplete="off" novalidate>' +
        '<h2 class="modal-title">' + (m.edit ? 'Update password' : 'Add password') + '</h2>' +
        '<p class="modal-sub">Rave encrypts saved logins with Windows DPAPI on this PC. Saving with the same website and username updates that login.</p>' +
        '<div class="field"><label for="pw-origin">Website</label><input class="text-input" id="pw-origin" name="origin" type="text" value="' + esc(m.origin) + '" placeholder="example.com" spellcheck="false" autocomplete="off"' + (!m.edit ? ' data-autofocus' : '') + '></div>' +
        '<div class="field"><label for="pw-username">Username or email</label><input class="text-input" id="pw-username" name="username" type="text" value="' + esc(m.username) + '" placeholder="you@example.com" spellcheck="false" autocomplete="off"></div>' +
        '<div class="field"><label for="pw-password">' + (m.edit ? 'New password' : 'Password') + '</label><div class="pw-wrap"><input class="text-input" id="pw-password" name="password" type="password" value="" placeholder="' + (m.edit ? 'Enter a new password' : 'Your password') + '" autocomplete="new-password"' + (m.edit ? ' data-autofocus' : '') + '><button type="button" class="icon-btn" data-action="toggle-pw-vis" title="Show password" aria-label="Show password">' + ic('i-eye') + '</button></div></div>' +
        '<div class="modal-error" id="modal-error" style="display:none;color:var(--danger);font-size:12.5px;margin-top:10px"></div>' +
        '<div class="modal-actions"><button type="button" class="btn ghost" data-action="modal-close">Cancel</button><button type="submit" class="btn primary">' + (m.edit ? 'Update login' : 'Save password') + '</button></div></form>';
    } else if (m.type === 'confirm-password-delete') {
      html = '<form id="modal-form">' +
        '<h2 class="modal-title">Delete saved password?</h2>' +
        '<p class="modal-sub">This removes the login for <b>' + esc(m.origin || '') + '</b>' + (m.username ? ' (' + esc(m.username) + ')' : '') + ' from Rave\\u2019s encrypted vault on this PC. It can\\u2019t be undone.</p>' +
        '<div class="modal-actions"><button type="button" class="btn ghost" data-action="modal-close">Cancel</button><button type="submit" class="btn danger" data-autofocus>Delete password</button></div></form>';
    } else if (m.type === 'confirm-ext-remove') {
      html = '<form id="modal-form">' +
        '<h2 class="modal-title">Remove extension?</h2>' +
        '<p class="modal-sub">This deletes <b>' + esc(m.name || m.id || '') + '</b> from Rave’s extensions folder on this PC. It can’t be undone. You can add it again from a file or the Chrome Web Store.</p>' +
        '<div class="modal-actions"><button type="button" class="btn ghost" data-action="modal-close">Cancel</button><button type="submit" class="btn danger" data-autofocus>Remove extension</button></div></form>';
    } else if (m.type === 'confirm-clear-history') {
      var labels = { hour: 'the last hour', day: 'the last 24 hours', week: 'the last 7 days', all: 'all time' };
      html = '<form id="modal-form">' +
        '<h2 class="modal-title">Clear browsing history?</h2>' +
        '<p class="modal-sub">This removes history entries from <b>' + esc(labels[m.scope] || 'all time') + '</b> stored in Rave. Your Brave profile is never touched. This can\'t be undone.</p>' +
        '<div class="modal-actions"><button type="button" class="btn ghost" data-action="modal-close">Cancel</button><button type="submit" class="btn danger" data-autofocus>Clear history</button></div></form>';
    }
    card.innerHTML = html;
  }

  function openModal(m) {
    closePopovers(true);
    hideSuggestions();
    modal = m;
    renderModal();
    $('modal-backdrop').hidden = false;
    scheduleOverlayReport();
    setTimeout(function () {
      var card = $('modal-card');
      if (!card || !modal) return;
      var first = card.querySelector('[data-autofocus]') || card.querySelector('input, button');
      if (first) {
        try { first.focus({ preventScroll: true }); if (first.select) first.select(); } catch (_) {}
      }
    }, 20);
  }

  function closeModal() {
    if (!modal) return;
    modal = null;
    var bd = $('modal-backdrop');
    if (bd) bd.hidden = true;
    var card = $('modal-card');
    if (card) card.innerHTML = '';
    scheduleOverlayReport();
  }

  function openBookmarkModal(bm) {
    var bar = !!(S && S.settings.bookmark_bar_visible);
    if (bm) {
      openModal({
        type: 'bookmark-edit', id: bm.id, title: bm.title || '', url: bm.url || '',
        folder: bm.folder || (bm.in_bar ? 'Bookmarks bar' : 'Other bookmarks'), in_bar: !!bm.in_bar
      });
    } else {
      openModal({ type: 'bookmark-add', id: 0, title: '', url: '', folder: bar ? 'Bookmarks bar' : 'Other bookmarks', in_bar: bar });
    }
  }

  function openPasswordModal(p) {
    if (p) openModal({ type: 'password-add', edit: true, origin: p.origin || '', username: p.username || '' });
    else openModal({ type: 'password-add', edit: false, origin: '', username: '' });
  }

  function openClearHistoryModal(scope) {
    openModal({ type: 'confirm-clear-history', scope: scope || 'all' });
  }

  // ------------------------------------------------------------------ history view state

  function resetHistory() {
    clearTimeout(hist.timer);
    hist.q = '';
    hist.items = [];
    hist.total = 0;
    hist.loading = false;
    hist.loaded = false;
    hist.seq++;
  }

  function requestHistory(append) {
    if (!S || S.is_web || S.view !== 'history') return;
    if (append) {
      if (hist.loading) return;
      hist.seq++;
      hist.loading = true;
      renderHistoryList();
      send({ cmd: 'history:query', q: hist.q || '', offset: hist.items.length, limit: 50, seq: hist.seq });
    } else {
      hist.seq++;
      hist.loading = true;
      renderHistoryList();
      send({ cmd: 'history:query', q: hist.q || '', offset: 0, limit: 50, seq: hist.seq });
    }
  }

  function onHistoryResult(ev) {
    if (!ev || Number(ev.seq) !== hist.seq) return;
    hist.total = Number(ev.total) || 0;
    var items = Array.isArray(ev.items) ? ev.items : [];
    if ((Number(ev.offset) || 0) === 0) hist.items = items;
    else hist.items = hist.items.concat(items);
    hist.loading = false;
    hist.loaded = true;
    if (S && !S.is_web && S.view === 'history') renderHistoryList();
  }

  function renderHistoryList() {
    var box = $('hist-list');
    if (!box) return;
    if (!hist.loaded) {
      box.innerHTML = '<div class="empty"><div class="empty-ic">' + ic('i-history') + '</div><h3>' + (hist.q ? 'Searching history\u2026' : 'Loading history\u2026') + '</h3></div>';
      return;
    }
    if (!hist.items.length) {
      var query = hist.q.trim();
      box.innerHTML = '<div class="empty"><div class="empty-ic">' + ic(query ? 'i-search' : 'i-history') + '</div><h3>' +
        (query ? 'No matches for \u201c' + esc(query) + '\u201d' : 'No browsing history yet') + '</h3><p>' +
        (query ? 'Try a different word, or search for a site you visited.' : 'Pages you visit in normal tabs appear here. Private tabs never save history.') + '</p>' +
        (query ? '<button type="button" class="btn ghost" data-action="hist-clear-search">Clear search</button>' : '') + '</div>';
      return;
    }
    var html = '<div class="card">';
    for (var i = 0; i < hist.items.length; i++) {
      var e = hist.items[i];
      html += '<div class="row">' + fav(e.letter, e.hue, 'avatar', e.url) +
        '<div class="row-main"><button type="button" class="row-title link" data-action="open-url" data-url="' + esc(e.url) + '" title="' + esc(e.url) + '">' + esc(e.title || e.url) + '</button>' +
        '<div class="row-sub">' + esc(e.host || '') + '</div></div>' +
        '<div class="row-meta"><div title="' + esc(fmtFull(e.last_visit)) + '">' + esc(fmtWhen(e.last_visit)) + '</div><div>' + esc(visitsLabel(e.visit_count)) + '</div></div>' +
        '<div class="row-actions"><button type="button" class="icon-btn danger" data-action="hist-delete" data-url="' + esc(e.url) + '" title="Remove from history" aria-label="Remove from history">' + ic('i-trash') + '</button></div></div>';
    }
    if (hist.items.length < hist.total) {
      html += '<div class="more-row"><button type="button" class="btn ghost" data-action="hist-load-more"' + (hist.loading ? ' disabled' : '') + '>' + (hist.loading ? 'Loading\u2026' : 'Load more') + '</button></div>';
    } else {
      var shown = hist.items.length >= 5 ? '<div class="more-row" style="color:var(--text-3);font-size:12px;padding-bottom:12px">' + (hist.total === 1 ? '1 entry' : hist.total.toLocaleString() + ' entries') + '</div>' : '';
      html += shown;
    }
    box.innerHTML = html + '</div>';
  }

  // ------------------------------------------------------------------ password list

  function renderPasswordList() {
    var box = $('pw-list');
    if (!box || !S) return;
    var pws = S.passwords || [];
    if (!pws.length) {
      box.innerHTML = '<div class="empty"><div class="empty-ic">' + ic('i-key') + '</div><h3>No saved passwords</h3><p>Add a login here, or import saved logins from Brave. Rave keeps them in an encrypted vault tied to your Windows account.</p><button type="button" class="btn primary" data-action="password-add">' + ic('i-plus') + '<span>Add password</span></button></div>';
      return;
    }
    var html = '<div class="card">';
    for (var i = 0; i < pws.length; i++) {
      var p = pws[i];
      var isOpen = Object.prototype.hasOwnProperty.call(revealed, p.id);
      var originText = String(p.origin || '').replace(/^https?:\/\//, '');
      html += '<div class="row">' + fav(letterOf(originText, p.origin), hueOf(p.origin), 'avatar', 'https://' + p.origin) +
        '<div class="row-main"><div class="row-title">' + esc(originText) + '</div>' +
        '<div class="row-sub">' + (p.username ? esc(p.username) : '<span style="opacity:.72">No username saved</span>') + '</div>' +
        (isOpen ? '<div class="pw-text" style="margin-top:5px">' + esc(revealed[p.id]) + '</div>' : '') + '</div>' +
        '<div class="row-actions">' +
        '<button type="button" class="icon-btn' + (isOpen ? ' on' : '') + '" data-action="password-reveal" data-id="' + p.id + '" title="' + (isOpen ? 'Hide password' : 'Show password') + '" aria-label="' + (isOpen ? 'Hide password' : 'Show password') + '">' + ic(isOpen ? 'i-eye-off' : 'i-eye') + '</button>' +
        '<button type="button" class="icon-btn" data-action="password-copy" data-id="' + p.id + '" title="Copy password" aria-label="Copy password">' + ic('i-copy') + '</button>' +
        '<button type="button" class="icon-btn" data-action="password-edit" data-id="' + p.id + '" title="Update password" aria-label="Update password">' + ic('i-edit') + '</button>' +
        '<button type="button" class="icon-btn danger" data-action="password-delete" data-id="' + p.id + '" title="Delete login" aria-label="Delete login">' + ic('i-trash') + '</button>' +
        '</div></div>';
    }
    box.innerHTML = html + '</div>';
  }

  // ------------------------------------------------------------------ view: New Tab

  function quickTile(view, title, sub, icon) {
    return '<button type="button" class="tile" data-action="goto-view" data-view="' + view + '">' +
      '<span class="tile-ic">' + ic(icon) + '</span>' +
      '<span class="tile-title">' + esc(title) + '</span>' +
      '<span class="tile-sub">' + esc(sub) + '</span></button>';
  }

  function topSitesHtml() {
    var ts = S.top_sites || [];
    var tiles;
    if (ts.length) {
      tiles = ts.slice(0, 24).map(function (t) {
        return '<button type="button" class="nt-site" data-action="open-url" data-url="' + esc(t.url) + '" title="' + esc((t.title || t.host || t.url) + '\n' + t.url) + '" aria-label="' + esc(t.title || t.host || t.url) + '">' +
          fav(t.letter, t.hue, 'nt-fav', t.url) +
          '<span class="nt-site-label">' + esc(t.title || t.host || t.url) + '</span></button>';
      }).join('');
    } else {
      function quick(view, title, icon) {
        return '<button type="button" class="nt-site" data-action="goto-view" data-view="' + view + '" title="' + esc(title) + '" aria-label="' + esc(title) + '">' +
          '<span class="nt-fav nt-quick-ic">' + ic(icon) + '</span><span class="nt-site-label">' + esc(title) + '</span></button>';
      }
      tiles = quick('history', 'History', 'i-history') + quick('bookmarks', 'Bookmarks', 'i-bookmark') +
        quick('downloads', 'Downloads', 'i-download') + quick('passwords', 'Passwords', 'i-key') +
        quick('extensions', 'Extensions', 'i-puzzle') + quick('settings', 'Settings', 'i-gear');
    }
    return '<div class="nt-dock" aria-label="Shortcuts"><div class="nt-dock-track">' + tiles + '</div></div>';
  }

  function buildMigrationBanner() {
    if (!S || S.settings.migration_banner_dismissed) return '';
    if (S.importing) {
      var prev = S.migration;
      return '<div class="mig"><div class="mig-spin" style="margin:8px 4px 0 4px"></div><div class="mig-body">' +
        '<div class="mig-title">' + (prev ? 'Checking Brave for new data\u2026' : 'Bringing your Brave data over\u2026') + '</div>' +
        '<div class="mig-text">Copying bookmarks, history, saved passwords, cookies and settings from your Brave profile. Import is read-only \· Brave is left untouched.</div>' +
        '</div></div>';
    }
    if (S.migration) {
      var r = S.migration;
      var warns = (r.warnings || []).map(function (w) {
        return '<li>' + ic('i-warning') + '<span>' + esc(w) + '</span></li>';
      }).join('');
      var errHtml = S.import_error
        ? '<div class="mig err" style="margin-top:12px"><div class="mig-body"><div class="mig-title">The latest import attempt failed</div><div class="mig-text">' + esc(S.import_error) + '</div></div></div>'
        : '';
      return '<div class="mig"><div class="mig-ic">' + ic('i-check') + '</div><div class="mig-body">' +
        '<div class="mig-title">Your Brave data is now in Rave</div>' +
        '<div class="mig-text">Imported from ' + esc(r.source || 'Brave') + ' on ' + esc(fmtFull(r.timestamp)) + '. Your Brave profile was only read, never changed.</div>' +
        '<div class="mig-stats">' + migStats(r) + '</div>' +
        (warns ? '<ul class="mig-warns">' + warns + '</ul>' : '') +
        '<div class="mig-actions"><button type="button" class="btn primary" data-action="goto-view" data-view="about">View details</button>' +
        '<button type="button" class="btn ghost" data-action="import-run">Import again</button>' +
        '<button type="button" class="btn ghost" data-action="import-dismiss">Dismiss</button></div>' +
        errHtml + '</div></div>';
    }
    if (S.import_error) {
      return '<div class="mig err"><div class="mig-ic">' + ic('i-warning') + '</div><div class="mig-body">' +
        '<div class="mig-title">Brave data wasn\u2019t imported</div>' +
        '<div class="mig-text">' + esc(S.import_error) + '</div>' +
        '<div class="mig-text" style="margin-top:4px">You can try again, or import later from the menu. Rave never modifies your Brave profile.</div>' +
        '<div class="mig-actions"><button type="button" class="btn primary" data-action="import-run">' + ic('i-refresh') + '<span>Try again</span></button>' +
        '<button type="button" class="btn ghost" data-action="import-dismiss">Dismiss</button></div></div></div>';
    }
    return '';
  }

  function viewPrivateNewtab() {
    var eng = esc(engineLabel(S.settings.search_engine));
    return '<div class="nt"><div class="nt-center" style="padding-top:48px">' +
      '<div class="nt-brand" style="margin-bottom:14px"><span class="priv-mark">' + ic('i-incog') + '</span><span class="nt-word">Private tab</span></div>' +
      '<div class="nt-tag" style="max-width:480px;line-height:1.55;margin-bottom:24px">You\u2019re browsing privately. Rave won\u2019t save history, passwords, or autofill from this tab, and private cookies stay apart from your normal session.</div>' +
      '<form class="nt-search" id="nt-search-form" autocomplete="off" role="search">' + ic('i-search') +
      '<input id="nt-search-input" type="text" placeholder="Search privately with ' + eng + '" aria-label="Search privately" autocomplete="off" spellcheck="false">' +
      '<button class="nt-go" type="submit">Search</button></form>' +
      '<div class="nt-incog-cards">' +
      '<div class="incog-card">' + ic('i-shield') + '<b>Nothing remembered</b><span>This tab won\u2019t appear in history or address-bar suggestions.</span></div>' +
      '<div class="incog-card">' + ic('i-key') + '<b>No saved logins filled</b><span>Passwords and autofill stay off in private tabs.</span></div>' +
      '<div class="incog-card">' + ic('i-lock') + '<b>Separate cookie jar</b><span>Private cookies are kept apart from your normal session.</span></div>' +
      '</div>' +
      '<div class="nt-foot" style="margin-top:18px">Downloads and bookmarks you add are still saved.</div>' +
      '</div></div>';
  }

  function viewNewtab() {
    if (S.active_incognito) return viewPrivateNewtab();
    var eng = esc(engineLabel(S.settings.search_engine));
    var banner = buildMigrationBanner();
    var html = '<div class="nt">';
    if (banner) html += '<div class="nt-top">' + banner + '</div>';
    html += '<button type="button" class="nt-customize" data-action="goto-view" data-view="settings">' + ic('i-gear') + '<span>Customize</span></button>' +
      '<div class="nt-center">' +
      '<div class="rave-wordmark nt-wordmark" role="img" aria-label="Rave"></div>' +
      '<form class="nt-search" id="nt-search-form" autocomplete="off" role="search">' + ic('i-search') +
      '<input id="nt-search-input" type="text" placeholder="Search with ' + eng + ' or enter an address" aria-label="Search or enter address" autocomplete="off" spellcheck="false">' +
      '</form>' +
      topSitesHtml() +
      '</div>' +
      '<div class="nt-foot"><button type="button" data-action="goto-view" data-view="settings">Settings</button><span>\·</span>' +
      '<button type="button" data-action="goto-view" data-view="extensions">Extensions</button><span>\·</span>' +
      '<button type="button" data-action="goto-view" data-view="history">History</button><span>\·</span>' +
      '<button type="button" data-action="goto-view" data-view="bookmarks">Bookmarks</button><span>\·</span>' +
      '<button type="button" data-action="goto-view" data-view="privacy">Privacy</button><span>\·</span>' +
      '<button type="button" data-action="goto-view" data-view="terms">Terms</button><span>\·</span>' +
      '<button type="button" data-action="goto-view" data-view="about">About</button></div>' +
      '</div>';
    return html;
  }

  // ------------------------------------------------------------------ view: Setup wizard

  var wizStep = 0;
  var WIZ_STEPS = 5;

  function wizRefresh() {
    viewSig = null;
    syncView(true);
  }

  function wizSummary() {
    var th = S.settings.theme || 'system';
    var thLabel = th === 'light' ? 'Light' : th === 'dark' ? 'Dark' : 'Match Windows';
    var imp = S.migration ? 'Imported from Brave' : (S.import_error ? 'Not imported' : 'Skipped');
    return '<div class="wiz-sum"><div><span>Appearance</span><b>' + esc(thLabel) + '</b></div>' +
      '<div><span>Search engine</span><b>' + esc(engineLabel(S.settings.search_engine)) + '</b></div>' +
      '<div><span>Brave data</span><b>' + esc(imp) + '</b></div></div>';
  }

  function wizImportBody() {
    if (S.importing) {
      return '<div class="wiz-imp"><div class="mig-spin"></div><div><b>Copying your Brave data\u2026</b><span>Bookmarks, history, passwords, cookies and settings. Rave only reads your Brave profile.</span></div></div>';
    }
    if (S.migration) {
      return '<div class="wiz-imp ok"><div class="wiz-imp-ic">' + ic('i-check') + '</div><div><b>Your Brave data is in Rave</b><span>Imported on ' + esc(fmtFull(S.migration.timestamp)) + '. You can import again at any time.</span></div></div>' +
        '<div class="wiz-row"><button type="button" class="btn ghost" data-action="import-run">' + ic('i-refresh') + '<span>Import again</span></button></div>';
    }
    var err = S.import_error ? '<div class="wiz-err">' + ic('i-warning') + '<span>' + esc(S.import_error) + '</span></div>' : '';
    return '<div class="wiz-imp"><div class="wiz-imp-ic">' + ic('i-folder') + '</div><div><b>Bring your Brave data over</b><span>Bookmarks, history, saved passwords, cookies and settings. Rave only reads your Brave profile and never changes it.</span></div></div>' + err +
      '<div class="wiz-row"><button type="button" class="btn primary" data-action="import-run">' + ic('i-download') + '<span>' + (S.import_error ? 'Try again' : 'Import from Brave') + '</span></button></div>' +
      '<div class="wiz-hint">You can skip this and import later from the menu.</div>';
  }

  function viewWelcome() {
    var step = Math.max(0, Math.min(WIZ_STEPS - 1, wizStep));
    var theme = S.settings.theme || 'system';
    var engine = S.settings.search_engine || 'brave';
    var body = '';
    if (step === 0) {
      body = '<div class="rave-wordmark wiz-mark" role="img" aria-label="Rave"></div>' +
        '<h1 class="wiz-h1">Welcome to Rave</h1>' +
        '<p class="wiz-p">A fast, private browser from the ground up. Let\u2019s set a few things the way you like them. You can change any choice later in Settings.</p>' +
        '<ul class="wiz-list"><li>' + ic('i-shield') + '<span>Ad blocking and tracker protection are on by default.</span></li>' +
        '<li>' + ic('i-lock') + '<span>Private tabs never save history or passwords.</span></li>' +
        '<li>' + ic('i-folder') + '<span>Bring your bookmarks and passwords from Brave in one click.</span></li></ul>';
    } else if (step === 1) {
      var opt = function (val, title, sub) {
        return '<button type="button" class="wiz-opt' + (theme === val ? ' on' : '') + '" data-action="wizard-theme" data-theme="' + val + '">' +
          '<span class="wiz-prev ' + val + '"><i></i><i></i><i></i><i></i></span><b>' + title + '</b><span>' + sub + '</span></button>';
      };
      body = '<h1 class="wiz-h1">Choose how Rave looks</h1><p class="wiz-p">Pick a theme. The preview changes right away.</p>' +
        '<div class="wiz-opts">' + opt('light', 'Light', 'Bright pages, light toolbar') + opt('dark', 'Dark', 'Dim pages, dark toolbar') + opt('system', 'Match Windows', 'Follows your Windows theme') + '</div>';
    } else if (step === 2) {
      var list = allEngines().map(function (e) {
        return '<button type="button" class="wiz-eng' + (engine === e[0] ? ' on' : '') + '" data-action="wizard-engine" data-engine="' + esc(e[0]) + '">' +
          '<span>' + esc(e[1]) + '</span>' + (engine === e[0] ? ic('i-check') : '') + '</button>';
      }).join('');
      body = '<h1 class="wiz-h1">Pick your search engine</h1><p class="wiz-p">Rave uses this for searches from the address bar and New Tab.</p>' +
        '<div class="wiz-engines">' + list + '</div>';
    } else if (step === 3) {
      body = '<h1 class="wiz-h1">Bring your data from Brave</h1><p class="wiz-p">Move over in one click. Nothing in Brave is changed.</p>' + wizImportBody();
    } else {
      body = '<div class="wiz-done-ic">' + ic('i-check') + '</div><h1 class="wiz-h1">You\u2019re all set</h1><p class="wiz-p">Here is what Rave will use. You can change anything later in Settings.</p>' + wizSummary();
    }
    var dots = '';
    for (var i = 0; i < WIZ_STEPS; i++) {
      dots += '<button type="button" class="wiz-dot' + (i === step ? ' on' : '') + (i < step ? ' past' : '') + '" data-action="wizard-step" data-step="' + i + '" aria-label="Step ' + (i + 1) + ' of ' + WIZ_STEPS + '"></button>';
    }
    var right;
    if (step < WIZ_STEPS - 1) {
      right = '<button type="button" class="btn ghost" data-action="wizard-skip">' + (step === 3 ? 'Skip' : 'Skip setup') + '</button>' +
        '<button type="button" class="btn primary" data-action="wizard-next"><span>' + (step === 3 ? 'Continue' : 'Next') + '</span>' + ic('i-chev-right') + '</button>';
    } else {
      right = '<button type="button" class="btn primary" data-action="wizard-finish">' + ic('i-check') + '<span>Start browsing</span></button>';
    }
    var nav = '<div class="wiz-nav">' +
      (step > 0 ? '<button type="button" class="btn ghost" data-action="wizard-back">' + ic('i-back') + '<span>Back</span></button>' : '<span class="wiz-spacer"></span>') +
      '<div class="wiz-dots">' + dots + '</div><div class="wiz-actions">' + right + '</div></div>';
    return '<div class="wiz"><div class="wiz-card">' + body + nav + '</div></div>';
  }

  // ------------------------------------------------------------------ view: Privacy and Terms

  function viewPrivacy() {
    return '<div class="page legal"><div class="page-head"><div><div class="nt-kicker">Legal</div><h1>Privacy</h1><div class="sub">What Rave stores on this PC and what leaves it.</div></div></div>' +
      '<div class="card" style="padding:6px 20px 16px">' +
      '<div class="meta" style="padding:14px 0 2px">Last updated: Rave ' + esc(S.version) + '</div>' +
      '<h2>Data stored on this PC</h2>' +
      '<p>Rave keeps its data in %LOCALAPPDATA%\\Rave. This includes bookmarks, history, the open tab session, downloads, settings, cookies and site storage held by the WebView2 profile, imported extensions, and the ad-block filter lists. Nothing in this folder is sent to us.</p>' +
      '<h2>Passwords</h2>' +
      '<p>Saved logins sit in vault.dat in the Rave data folder. Rave encrypts the vault with Windows DPAPI, so only your Windows account on this PC can unlock it. Plain passwords are never written to disk by Rave.</p>' +
      '<h2>Network requests</h2>' +
      '<p>Web pages load directly from the sites you visit through the system WebView2 engine. Rave has no account system, no sync service, and no telemetry.</p>' +
      '<p>Two features use other servers:</p>' +
      '<ul><li>Ad-block filter lists download from easylist.to and are cached locally for five days.</li>' +
      '<li>The Google AI panel opens a Google AI Mode search in a tab. The text you enter goes to Google under Google\u2019s privacy policy.</li></ul>' +
      '<h2>Brave import</h2>' +
      '<p>The Brave import reads files from your Brave profile. It only reads. It never writes to the Brave profile. Imported data stays on this PC.</p>' +
      '<h2>Private tabs</h2>' +
      '<p>Private tabs do not add history entries, do not fill saved passwords, and keep their cookies apart from normal tabs. Downloads you start in a private tab and bookmarks you add are still saved.</p>' +
      '</div></div>';
  }

  function viewTerms() {
    return '<div class="page legal"><div class="page-head"><div><div class="nt-kicker">Legal</div><h1>Terms</h1><div class="sub">The terms for using Rave on this PC.</div></div></div>' +
      '<div class="card" style="padding:6px 20px 16px">' +
      '<div class="meta" style="padding:14px 0 2px">Rave ' + esc(S.version) + '</div>' +
      '<h2>The software</h2>' +
      '<p>Rave is released under the MIT License. You can use, copy, and modify it under that license. The software is provided as is, without warranty of any kind.</p>' +
      '<h2>Your responsibility</h2>' +
      '<p>You are responsible for the sites you visit and the files you download. Rave does not control web content. Ad blocking can hide parts of a page that a site needs, so you can turn Shields off per browser from the Settings page.</p>' +
      '<h2>Third-party services</h2>' +
      '<p>Web pages, filter lists, extensions, and Google AI Mode follow the terms and privacy policies of their own providers. Rave is an independent project. It is not affiliated with or endorsed by Brave Software, Google, or Microsoft. Brave is a trademark of Brave Software, Inc. Google is a trademark of Google LLC.</p>' +
      '<h2>No warranty</h2>' +
      '<p>To the extent permitted by law, the authors are not liable for data loss or damages that result from using Rave. Keep backups of important passwords and bookmarks.</p>' +
      '</div></div>';
  }

  // ------------------------------------------------------------------ view: History

  function historySub() {
    var n = Number(S.history_count) || 0;
    return n === 1 ? '1 page in your history' : n.toLocaleString() + ' pages in your history';
  }

  function viewHistory() {
    return '<div class="page">' +
      '<div class="page-head"><div><h1>History</h1><div class="sub">' + esc(historySub()) + '</div></div>' +
      '<div class="page-actions"><button type="button" class="btn ghost" id="hist-clear-btn" data-action="hist-clear-toggle" aria-haspopup="menu">' +
      ic('i-trash') + '<span>Clear browsing data</span>' + ic('i-chev-down') + '</button>' +
      '<div id="hist-clear-menu" class="popover" role="menu" hidden>' +
      '<button type="button" class="menu-item" role="menuitem" data-action="hist-clear-scope" data-scope="hour">Last hour</button>' +
      '<button type="button" class="menu-item" role="menuitem" data-action="hist-clear-scope" data-scope="day">Last 24 hours</button>' +
      '<button type="button" class="menu-item" role="menuitem" data-action="hist-clear-scope" data-scope="week">Last 7 days</button>' +
      '<div class="menu-sep"></div>' +
      '<button type="button" class="menu-item danger" role="menuitem" data-action="hist-clear-scope" data-scope="all">All time</button>' +
      '</div></div></div>' +
      '<div class="search-box">' + ic('i-search') +
      '<input id="hist-q" type="search" placeholder="Search history" autocomplete="off" spellcheck="false" value="' + esc(hist.q) + '" aria-label="Search history"></div>' +
      '<div id="hist-list"></div></div>';
  }

  // ------------------------------------------------------------------ view: Bookmarks

  function viewBookmarks() {
    var bms = S.bookmarks || [];
    var head = '<div class="page"><div class="page-head"><div><h1>Bookmarks</h1><div class="sub">' +
      (bms.length ? bms.length.toLocaleString() + (bms.length === 1 ? ' bookmark saved' : ' bookmarks saved') : 'Keep the pages you love one click away') +
      '</div></div><div class="page-actions"><button type="button" class="btn primary" id="bm-add-btn" data-action="bookmark-add">' +
      ic('i-plus') + '<span>Add bookmark</span></button></div></div>';
    if (!bms.length) {
      return head + '<div class="empty"><div class="empty-ic">' + ic('i-star') + '</div><h3>No bookmarks yet</h3>' +
        '<p>Bookmark pages with Ctrl+D or the star in the address bar, or add one by hand. Bookmarks imported from Brave live here too.</p>' +
        '<button type="button" class="btn primary" data-action="bookmark-add">' + ic('i-plus') + '<span>Add bookmark</span></button></div></div>';
    }
    var groups = {}, order = [];
    bms.forEach(function (b) {
      var f = (b.folder || '').trim() || (b.in_bar ? 'Bookmarks bar' : 'Other bookmarks');
      if (!groups[f]) { groups[f] = []; order.push(f); }
      groups[f].push(b);
    });
    function prio(name) { return name === 'Bookmarks bar' ? 0 : name === 'Other bookmarks' ? 1 : 2; }
    order.sort(function (a, b) { return prio(a) - prio(b) || a.localeCompare(b); });
    var html = head;
    order.forEach(function (folder) {
      var list = groups[folder];
      html += '<div class="card"><div class="card-title folder-title">' + ic('i-folder', 'ic-sm') + '<span>' + esc(folder) + '</span>' +
        '<span class="tag muted folder-count">' + list.length + '</span></div>';
      list.forEach(function (b) {
        html += '<div class="row">' + fav(letterOf(b.title, b.url), hueOf(b.url), 'avatar', b.url) +
          '<div class="row-main"><button type="button" class="row-title link" data-action="open-url" data-url="' + esc(b.url) + '" title="' + esc(b.url) + '">' + esc(b.title || b.url) + '</button>' +
          '<div class="row-sub">' + esc(prettyUrl(b.url)) + '</div></div>' +
          '<div class="row-actions"><button type="button" class="icon-btn" data-action="bookmark-edit" data-id="' + b.id + '" title="Edit bookmark" aria-label="Edit bookmark">' + ic('i-edit') + '</button>' +
          '<button type="button" class="icon-btn danger" data-action="bookmark-delete" data-id="' + b.id + '" title="Delete bookmark" aria-label="Delete bookmark">' + ic('i-trash') + '</button></div></div>';
      });
      html += '</div>';
    });
    return html + '</div>';
  }

  // ------------------------------------------------------------------ view: Downloads

  function downloadListSorted() {
    return (S.downloads || []).slice().sort(function (a, b) {
      return (Number(b.started_at) || 0) - (Number(a.started_at) || 0) || (Number(b.id) || 0) - (Number(a.id) || 0);
    });
  }

  function downloadStatusTag(st) {
    if (st === 'in_progress') return '<span class="tag accent">Downloading</span>';
    if (st === 'failed') return '<span class="tag err">Failed</span>';
    return '<span class="tag ok">Completed</span>';
  }

  function viewDownloads() {
    var list = downloadListSorted();
    var active = 0, finished = 0;
    list.forEach(function (d) { if (d.status === 'in_progress') active++; else finished++; });
    var sub = !list.length ? 'Files you download appear here'
      : (active ? active + ' downloading \u00b7 ' + list.length + ' total'
        : list.length.toLocaleString() + (list.length === 1 ? ' download' : ' downloads'));
    var head = '<div class="page"><div class="page-head"><div><h1>Downloads</h1><div class="sub">' + esc(sub) + '</div></div>' +
      '<div class="page-actions">' +
      '<button type="button" class="btn ghost" data-action="downloads-folder">' + ic('i-folder') + '<span>Show folder</span></button>' +
      '<button type="button" class="btn ghost" data-action="downloads-clear"' + (finished ? '' : ' disabled') + '>' + ic('i-trash') + '<span>Clear finished</span></button>' +
      '</div></div>';
    if (!list.length) {
      return head + '<div class="empty"><div class="empty-ic">' + ic('i-download') + '</div><h3>No downloads yet</h3>' +
        '<p>Files you download from the web appear here with quick actions to open them or show them in File Explorer.</p>' +
        '<button type="button" class="btn ghost" data-action="downloads-folder">' + ic('i-folder') + '<span>Open downloads folder</span></button></div></div>';
    }
    var html = head + '<div class="card">';
    list.forEach(function (d) {
      var name = d.filename || 'download';
      var inProg = d.status === 'in_progress';
      html += '<div class="row">' + fav(letterOf(name, d.url), hueOf(d.url), 'avatar', d.url) +
        '<div class="row-main"><div class="row-title" title="' + esc(name) + '">' + esc(name) + '</div>' +
        '<div class="row-sub" title="' + esc(d.path || '') + '">' + esc(d.path ? shortPath(d.path) : prettyUrl(d.url)) + '</div>' +
        '<div class="row-sub" style="opacity:.72">' + esc(prettyUrl(d.url)) + '</div></div>' +
        '<div class="row-meta"><div>' + downloadStatusTag(d.status) + '</div><div style="margin-top:4px" title="' + esc(fmtFull(d.started_at)) + '">' + esc(fmtWhen(d.started_at)) + '</div></div>' +
        '<div class="row-actions">' +
        (!inProg ? '<button type="button" class="icon-btn" data-action="download-open" data-id="' + d.id + '" title="Open file" aria-label="Open file">' + ic('i-external') + '</button>' +
          '<button type="button" class="icon-btn" data-action="download-show" data-id="' + d.id + '" title="Show in folder" aria-label="Show in folder">' + ic('i-folder') + '</button>' : '') +
        '<button type="button" class="icon-btn danger" data-action="download-remove" data-id="' + d.id + '" title="Remove from list" aria-label="Remove from list">' + ic('i-close') + '</button>' +
        '</div></div>';
    });
    return html + '</div></div>';
  }

  // ------------------------------------------------------------------ view: Passwords

  function viewPasswords() {
    var pws = S.passwords || [];
    var count = pws.length;
    return '<div class="page"><div class="page-head"><div><h1>Passwords</h1><div class="sub">' +
      (count ? count.toLocaleString() + (count === 1 ? ' saved login' : ' saved logins') + ' in your encrypted vault on this PC'
        : 'Saved logins open in normal tabs only') +
      '</div></div><div class="page-actions"><button type="button" class="btn primary" data-action="password-add">' + ic('i-plus') + '<span>Add password</span></button></div></div>' +
      '<div id="pw-list"></div>' +
      '<div class="card"><div class="card-note" style="padding:14px 0 12px;display:flex;gap:9px;align-items:flex-start">' +
      '<span style="color:var(--text-3);margin-top:1px">' + ic('i-lock', 'ic-sm') + '</span><span>Saving a login with the same website and username updates it. Rave seals the vault with Windows DPAPI so only your Windows account on this PC can unlock it. Autofill fills saved logins in normal tabs; private tabs never use them.</span></div></div>' +
      '</div>';
  }

  // ------------------------------------------------------------------ view: Extensions

  function viewExtensions() {
    var exts = S.extensions || [];
    var count = exts.length;
    var enabledCount = 0;
    exts.forEach(function (x) { if (x.enabled !== false) enabledCount++; });
    var disabledCount = count - enabledCount;
    var sub = count
      ? (count === 1 ? '1 extension installed' : count.toLocaleString() + ' extensions installed') +
        (disabledCount ? ' \u00b7 ' + enabledCount + ' on, ' + disabledCount + ' off' : ' \u00b7 loaded from your Rave extensions folder')
      : 'Add extensions from a folder, a .zip file, or the Chrome Web Store';
    var head = '<div class="page"><div class="page-head"><div><h1>Extensions</h1><div class="sub">' + sub + '</div></div><div class="page-actions">' +
      '<button type="button" class="btn ghost" data-action="extensions-open">' + ic('i-folder') + '<span>Open folder</span></button>' +
      '<button type="button" class="btn ghost" data-action="extensions-refresh">' + ic('i-refresh') + '<span>Refresh list</span></button>' +
      '</div></div>';
    var restart = S.restart_required
      ? '<div class="mig warn" style="margin-bottom:16px"><div class="mig-ic">' + ic('i-warning') + '</div><div class="mig-body"><div class="mig-title">Restart Rave to apply extension changes</div><div class="mig-text">Extensions load when Rave starts. Close Rave and open it again to load new, enabled, disabled or removed extensions.</div></div></div>'
      : '';

    // ---- Ad blocker card (global and per-site)
    var host = S.current_host || '';
    var shieldsOn = !!S.settings.shields_enabled;
    var globalOn = !!(shieldsOn && S.settings.adblock_enabled);
    var siteOn = !!S.adblock_site_on;
    var offSites = S.adblock_off_sites || [];
    var lists = Number(S.adblock_lists) || 0;
    var siteSub;
    if (!host) siteSub = 'Open a website to turn ad blocking off for that site only. Other sites stay protected.';
    else if (!shieldsOn) siteSub = 'Rave Shields are off in total. Turn them on in Settings first.';
    else if (!S.settings.adblock_enabled) siteSub = 'The ad blocker is off everywhere. Turn it on above first.';
    else if (siteOn) siteSub = 'On for ' + esc(host) + '. Turn it off to allow ads on this site only; other sites stay protected.';
    else siteSub = 'Off for ' + esc(host) + '. Other sites stay protected.';
    var adCard = '<div class="card"><div class="card-title">Ad blocker</div>' +
      '<div class="row setting-row"><div class="row-main"><div class="row-title">Block ads and trackers everywhere</div><div class="row-sub">Uses Brave\u2019s ad-block engine with EasyList and EasyPrivacy filters. ' +
      (lists > 0 ? (lists === 1 ? '1 filter list loaded.' : lists + ' filter lists loaded.') : 'Built-in filters are active while the full lists download.') +
      (shieldsOn ? '' : ' Rave Shields are off, so ad blocking is paused.') + '</div></div>' +
      '<label class="switch"><input type="checkbox" id="ext-global-adblock" data-setting="adblock_enabled"' + (S.settings.adblock_enabled ? ' checked' : '') + ' aria-label="Block ads and trackers everywhere"><span class="track"></span></label></div>' +
      '<div class="row setting-row"><div class="row-main"><div class="row-title">' + (host ? 'Block ads on ' + esc(host) : 'Block ads on this site') + '</div><div class="row-sub">' + siteSub + '</div></div>' +
      '<label class="switch' + (!host || !globalOn ? ' dim' : '') + '"><input type="checkbox" id="ext-site-adblock"' + (host && siteOn ? ' checked' : '') + (host && globalOn ? '' : ' disabled') + ' aria-label="Block ads on this site"><span class="track"></span></label></div>';
    if (offSites.length) {
      adCard += '<div class="ext-off-title">Sites where ads are not blocked</div><div class="engine-list">' + offSites.map(function (h) {
        return '<div class="row engine-row"><div class="row-main"><div class="row-title">' + esc(h) + '</div></div>' +
          '<div class="row-actions"><button type="button" class="btn ghost" style="height:28px;padding:0 11px;font-size:12.5px" data-action="adblock-site-on" data-host="' + esc(h) + '">Turn on</button></div></div>';
      }).join('') + '</div>';
    } else {
      adCard += '<div class="card-note" style="padding:10px 0 12px;border-top:1px solid var(--border-2)">Ads are blocked on every site. Open a website and use the switch above to allow ads there only.</div>';
    }
    adCard += '</div>';

    // ---- Installed extensions
    var listCard = '';
    if (count) {
      listCard = '<div class="card"><div class="card-title">Installed extensions</div>';
      exts.forEach(function (x) {
        var on = x.enabled !== false;
        var perms = x.permissions || [];
        var permText = perms.slice(0, 6).join(', ') + (perms.length > 6 ? ' +' + (perms.length - 6) : '');
        var meta = '<span class="mono">' + esc(x.id) + '</span>' + (x.version ? ' \u00b7 v' + esc(x.version) : '') + (permText ? ' \u00b7 ' + esc(permText) : '');
        listCard += '<div class="row ext-row' + (on ? '' : ' off') + '">' + fav(letterOf(x.name, x.id), hueOf(x.id), 'avatar') +
          '<div class="row-main"><div class="row-title">' + esc(x.name) + ' <span class="tag ' + (on ? 'ok' : 'muted') + '">' + (on ? 'On' : 'Off') + '</span></div>' +
          (x.description ? '<div class="row-sub ext-desc">' + esc(x.description) + '</div>' : '') +
          '<div class="row-sub"><span class="ext-meta">' + meta + '</span></div></div>' +
          '<div class="row-actions">' +
          '<label class="switch" title="' + (on ? 'Disable extension' : 'Enable extension') + '"><input type="checkbox" data-ext-toggle="' + esc(x.id) + '"' + (on ? ' checked' : '') + ' aria-label="Enable ' + esc(x.name) + '"><span class="track"></span></label>' +
          '<button type="button" class="icon-btn danger" data-action="ext-remove" data-id="' + esc(x.id) + '" data-name="' + esc(x.name) + '" title="Remove extension" aria-label="Remove ' + esc(x.name) + '">' + ic('i-trash') + '</button>' +
          '</div></div>';
      });
      listCard += '</div>';
    } else {
      listCard = '<div class="empty"><div class="empty-ic">' + ic('i-puzzle') + '</div><h3>No extensions yet</h3>' +
        '<p>Add an extension below from a folder, a .zip file, or the Chrome Web Store. You can also import the extensions installed in Brave.</p>' +
        '<button type="button" class="btn primary" data-action="import-run"' + (S.importing ? ' disabled' : '') + '>' + ic('i-refresh') + '<span>' + (S.importing ? 'Importing\u2026' : 'Import from Brave') + '</span></button></div>';
    }

    // ---- Add an extension
    var addCard = '<div class="card"><div class="card-title">Add an extension</div>' +
      '<form id="ext-add-form" class="engine-add" autocomplete="off" novalidate style="border-top:0;padding-top:2px">' +
      '<div class="engine-add-title">From a folder or .zip file</div>' +
      '<div class="row-sub" style="margin:0 0 8px">Use an unpacked extension folder or a zip of one. It must contain <span class="mono">manifest.json</span>. Rave copies it into its own extensions folder.</div>' +
      '<div class="engine-add-fields"><input class="text-input" id="ext-path" type="text" placeholder="C:\\Users\\you\\Downloads\\my-extension or my-extension.zip" aria-label="Extension folder or zip path" spellcheck="false">' +
      '<button type="submit" class="btn primary">' + ic('i-plus') + '<span>Add extension</span></button></div></form>' +
      '<form id="ext-store-form" class="engine-add" autocomplete="off" novalidate>' +
      '<div class="engine-add-title">From Chrome Web Store</div>' +
      '<div class="row-sub" style="margin:0 0 8px">Paste a Chrome Web Store link or its 32-letter extension ID. Rave downloads the extension and installs it into Rave, not Chrome. On the Chrome Web Store itself, the <b>Add to Chrome</b> button becomes <b>Add to Rave</b>.</div>' +
      '<div class="engine-add-fields"><input class="text-input" id="ext-store" type="text" placeholder="https://chromewebstore.google.com/detail/... or extension ID" aria-label="Chrome Web Store link or extension ID" spellcheck="false">' +
      '<button type="submit" class="btn primary">' + ic('i-download') + '<span>Install in Rave</span></button></div></form></div>';

    // ---- Help
    var help = '<div class="card"><div class="card-title">How extensions work</div>' +
      '<div class="card-note" style="padding-top:2px">Rave runs on the Windows WebView2 engine and loads unpacked extensions (the same format Brave and Chrome use). Switch an extension off to move it to Rave\u2019s disabled folder, turn it back on to return it, or remove it to delete its files from this PC. Extensions load when Rave starts, so restart Rave after you add, enable, disable or remove one. Extensions that need browser APIs WebView2 does not provide may not work fully.</div></div>';

    return head + restart + adCard + listCard + addCard + help + '</div>';
  }

  // ------------------------------------------------------------------ view: Settings

  function toggleRow(title, sub, key, on, extraClass) {
    return '<div class="row setting-row' + (extraClass ? ' ' + extraClass : '') + '">' +
      '<div class="row-main"><div class="row-title">' + esc(title) + '</div><div class="row-sub">' + esc(sub) + '</div></div>' +
      '<label class="switch"><input type="checkbox" id="set-' + key + '" data-setting="' + key + '"' + (on ? ' checked' : '') + ' aria-label="' + esc(title) + '"><span class="track"></span></label></div>';
  }

  function viewSettings() {
    var s = S.settings || {};
    var theme = s.theme || 'system';
    function segBtn(val, label) {
      var on = theme === val;
      return '<button type="button" data-action="set-theme" data-theme="' + val + '" class="' + (on ? 'on' : '') + '" aria-pressed="' + (on ? 'true' : 'false') + '">' + label + '</button>';
    }
    var engineOpts = allEngines().map(function (e) {
      return '<option value="' + e[0] + '"' + (s.search_engine === e[0] ? ' selected' : '') + '>' + esc(e[1]) + '</option>';
    }).join('');
    var customs = s.custom_engines || [];
    var customsHtml = '';
    if (customs.length) {
      customsHtml = '<div class="engine-list">' + customs.map(function (c) {
        return '<div class="row engine-row"><div class="row-main"><div class="row-title">' + esc(c.name || c.id) + '</div>' +
          '<div class="row-sub mono">' + esc(c.url) + '</div></div>' +
          '<div class="row-actions"><button type="button" class="icon-btn danger" data-action="engine-remove" data-id="' + esc(c.id) + '" title="Remove search engine" aria-label="Remove search engine">' + ic('i-trash') + '</button></div></div>';
      }).join('') + '</div>';
    }
    var engineAdd = '<form id="engine-add-form" class="engine-add" autocomplete="off" novalidate>' +
      '<div class="engine-add-title">Add a search engine</div>' +
      '<div class="engine-add-fields">' +
      '<input class="text-input" id="eng-name" type="text" placeholder="Name, e.g. My Engine" aria-label="Search engine name" spellcheck="false">' +
      '<input class="text-input" id="eng-url" type="text" placeholder="https://example.com/search?q=%s" aria-label="Search URL with %s" spellcheck="false">' +
      '<button type="submit" class="btn primary">' + ic('i-plus') + '<span>Add</span></button>' +
      '</div>' +
      '<div class="card-note" style="padding:8px 0 0">Put <span class="mono">%s</span> where the search text goes. OpenSearch and Mycroft lists use this format. The new engine becomes your active search engine.</div>' +
      '</form>';
    var histCount = Number(S.history_count) || 0;
    var mig = S.migration;
    var migHtml = '<div class="card"><div class="card-title">Brave data</div>' +
      '<div class="card-note" style="padding-top:2px">' +
      (mig ? 'Imported from <b>' + esc(mig.source) + '</b> on ' + esc(fmtFull(mig.timestamp)) + '.'
        : 'No Brave data has been imported yet. If Brave is installed on this PC, import copies your bookmarks, history, saved logins and settings.') +
      (S.importing ? ' <span style="color:var(--accent);font-weight:600">Importing\\u2026</span>' : '') +
      '</div>' +
      (mig ? '<div class="mig-stats" style="margin:0 0 12px">' + migStats(mig) + '</div>' : '') +
      (S.import_error ? '<div class="card-note" style="color:var(--danger)">Last import failed: ' + esc(S.import_error) + '</div>' : '') +
      '<div class="card-note" style="padding-top:0">Import copies data into Rave only \\· your Brave profile is read, never changed. Cookies and signed-in sessions can only be read while Brave is completely closed; if they were skipped, close Brave and import again.</div>' +
      '<div style="display:flex;flex-wrap:wrap;gap:8px;padding:0 0 14px">' +
      '<button type="button" class="btn ghost" data-action="import-run"' + (S.importing ? ' disabled' : '') + '>' + ic('i-refresh') + '<span>' + (S.importing ? 'Importing\\u2026' : (mig ? 'Import again' : 'Import Brave data')) + '</span></button>' +
      '<button type="button" class="btn ghost" data-cmd="settings:open_data">' + ic('i-folder') + '<span>Open Rave data folder</span></button>' +
      '</div></div>';
    return '<div class="page"><div class="page-head"><div><h1>Settings</h1><div class="sub">Make Rave feel at home. Changes save as you make them.</div></div></div>' +
      '<div class="card"><div class="card-title">Appearance</div>' +
      '<div class="row setting-row"><div class="row-main"><div class="row-title">Theme</div><div class="row-sub">Follow Windows, or keep Rave light or dark.</div></div>' +
      '<div class="segmented" role="group" aria-label="Theme">' + segBtn('system', 'System') + segBtn('light', 'Light') + segBtn('dark', 'Dark') + '</div></div>' +
      toggleRow('Show bookmarks bar', 'Keep bookmarks one click below the address bar. Toggle anytime with Ctrl+Shift+B.', 'bookmark_bar_visible', !!s.bookmark_bar_visible) +
      '</div>' +
      '<div class="card"><div class="card-title">Search</div>' +
      '<div class="row setting-row"><div class="row-main"><div class="row-title">Search engine</div><div class="row-sub">Used for searches from the address bar and New Tab. You can add your own engine below.</div></div>' +
      '<select class="select-input" id="set-engine" aria-label="Search engine">' + engineOpts + '</select></div>' +
      customsHtml + engineAdd +
      '</div>' +
      '<div class="card"><div class="card-title">Privacy and security</div>' +
      toggleRow('Shields', 'Block ads and trackers and clean tracking parameters from links.', 'shields_enabled', !!s.shields_enabled) +
      toggleRow('Block ads and trackers', 'Uses Brave\u2019s ad-block engine with EasyList and EasyPrivacy filters.', 'adblock_enabled', !!s.adblock_enabled) +
      toggleRow('Strip tracking parameters', 'Removes utm_*, fbclid, gclid, msclkid, igshid and similar from addresses. Turn off if a site relies on them.', 'strip_tracking_params', !!s.strip_tracking_params) +
      toggleRow('Camera and microphone access', 'Off by default. Sites never get camera or microphone access unless you allow it here.', 'allow_media_permissions', !!s.allow_media_permissions) +
      '<div class="row setting-row"><div class="row-main"><div class="row-title">Browsing history</div><div class="row-sub">' +
      (histCount ? histCount.toLocaleString() + (histCount === 1 ? ' page' : ' pages') + ' saved on this PC. Pages in private tabs are never saved.' : 'No pages saved yet. Pages in private tabs are never saved.') +
      '</div></div><div class="row-actions"><button type="button" class="btn ghost" style="color:var(--danger)" data-action="settings-clear-history"' + (histCount ? '' : ' disabled') + '>' + ic('i-trash') + '<span>Clear history\\u2026</span></button></div></div>' +
      '</div>' +
      '<div class="card"><div class="card-title">Performance</div>' +
      toggleRow('Memory Saver', 'Puts inactive tabs to sleep after a while and frees their memory. A sleeping tab reloads when you open it again.', 'memory_saver', !!s.memory_saver) +
      '</div>' +
      '<div class="card"><div class="card-title">Advanced</div>' +
      '<div class="row setting-row" style="border-top:0"><div class="row-main"><div class="row-title">Flags</div><div class="row-sub">Experimental settings like the flags on a Chromium browser. Downloads, animations, Memory Saver delay and icons live here.</div></div>' +
      '<div class="row-actions"><button type="button" class="btn ghost" data-action="goto-view" data-view="flags">Open rave://flags' + ic('i-chev-right') + '</button></div></div></div>' +
      '<div class="card"><div class="card-title">Startup</div>' +
      toggleRow('Reopen tabs on startup', 'Bring back the tabs you had open last time. Private tabs are never restored.', 'restore_tabs', !!s.restore_tabs) +
      '</div>' +
      '<div class="card"><div class="card-title">Extensions</div>' +
      '<div class="row setting-row" style="border-top:0"><div class="row-main"><div class="row-title">' + ((S.extensions || []).length ? (S.extensions.length + (S.extensions.length === 1 ? ' extension installed' : ' extensions installed')) : 'No extensions installed yet') + '</div><div class="row-sub">Extensions copied from Brave load from the Rave extensions folder.</div></div>' +
      '<div class="row-actions"><button type="button" class="btn ghost" data-action="goto-view" data-view="extensions">Manage extensions' + ic('i-chev-right') + '</button></div></div></div>' +
      migHtml +
      '<div class="card"><div class="card-title">Updates</div>' +
      '<div class="row setting-row" style="border-top:0"><div class="row-main"><div class="row-title">' + (S.update_available ? 'Rave ' + esc(S.update_available.version) + ' is available' : 'Rave ' + esc(S.version)) + '</div><div class="row-sub">' +
      (S.update_available
        ? 'You are on Rave ' + esc(S.version) + '. ' + (S.update_available.notes ? esc(String(S.update_available.notes).slice(0, 160)) : 'A newer version is ready to download.')
        : 'Rave looks for a newer version when it starts and every 6 hours.') +
      '</div></div><div class="row-actions">' +
      (S.update_available ? '<button type="button" class="btn primary" data-action="update-download">' + ic('i-download') + '<span>Update now</span></button>' : '') +
      '<button type="button" class="btn ghost" data-action="update-check">' + ic('i-refresh') + '<span>Check</span></button></div></div></div>' +
      '<div class="card"><div class="card-title">About</div>' +
      '<div class="row setting-row" style="border-top:0"><div class="row-main"><div class="row-title">Rave ' + esc(S.version) + '</div><div class="row-sub">Version details, migrated data, shortcuts, and what Rave does not copy from Brave.</div></div>' +
      '<div class="row-actions"><button type="button" class="btn ghost" data-action="goto-view" data-view="about">About Rave' + ic('i-chev-right') + '</button></div></div></div>' +
      '</div>';
  }

  // ------------------------------------------------------------------ view: About

  function krow(label, keys) {
    return '<div class="key-row"><span>' + esc(label) + '</span><span class="key-combo">' + keys + '</span></div>';
  }

  function viewAbout() {
    var r = S.migration, c = r ? (r.counts || {}) : {};
    var wv = S.webview_version ? ('v' + S.webview_version) : 'Not detected';
    function stat(n, label) {
      return '<div class="stat"><b>' + (Number(n) || 0).toLocaleString() + '</b><span>' + esc(label) + '</span></div>';
    }
    var statsHtml = '';
    if (r) {
      statsHtml = '<div class="stat-grid">' + stat(c.bookmarks, 'Bookmarks') + stat(c.history, 'History entries') +
        stat(c.logins, 'Saved logins') + stat(c.cookies_pending ? 0 : c.cookies, c.cookies_pending ? 'Cookies (locked)' : 'Cookies') +
        stat(c.extensions, 'Extensions') + '</div>';
      var extras = [];
      if (Number(c.autofill_entries) > 0) extras.push('<span class="tag muted">' + Number(c.autofill_entries).toLocaleString() + ' autofill ' + (c.autofill_entries === 1 ? 'entry' : 'entries') + '</span>');
      if (Number(c.search_engines) > 0) extras.push('<span class="tag muted">' + Number(c.search_engines).toLocaleString() + ' custom search ' + (c.search_engines === 1 ? 'engine' : 'engines') + '</span>');
      if (c.cookies_pending) extras.push('<span class="tag warn">Cookies skipped \\· close Brave and import again</span>');
      if (Number(c.cookies_failed) > 0) extras.push('<span class="tag warn">' + Number(c.cookies_failed).toLocaleString() + ' cookies failed</span>');
      if (Number(c.logins_failed) > 0) extras.push('<span class="tag err">' + Number(c.logins_failed).toLocaleString() + ' logins unreadable</span>');
      if (extras.length) statsHtml += '<div class="mig-stats" style="margin-top:-6px;margin-bottom:12px">' + extras.join('') + '</div>';
    }
    var migCard = '<div class="card"><div class="card-title">Migrated from Brave</div>' +
      (r ? '<div class="card-note" style="padding-top:2px">Imported from <b>' + esc(r.source) + '</b> profile <span class="mono">' + esc(r.profile || 'Default') + '</span> on ' + esc(fmtFull(r.timestamp)) + '. Rave only reads Brave\\u2019s files \\· nothing in Brave is changed.</div>' + statsHtml +
        (r.warnings && r.warnings.length ? '<ul class="bullet-list plain">' + r.warnings.map(function (w) {
          return '<li>' + ic('i-warning') + '<span>' + esc(w) + '</span></li>';
        }).join('') + '</ul>' : '')
        : '<div class="card-note" style="padding-top:2px">No Brave profile has been imported yet. If Brave is installed on this PC, import copies bookmarks, history, saved logins, cookies when available, and a few settings.</div>') +
      (S.importing ? '<div class="card-note" style="color:var(--accent);font-weight:600">Importing from Brave\\u2026</div>' : '') +
      (S.import_error ? '<div class="card-note" style="color:var(--danger)">Last import attempt failed: ' + esc(S.import_error) + '</div>' : '') +
      '<div style="display:flex;flex-wrap:wrap;gap:8px;padding:0 0 14px">' +
      '<button type="button" class="btn primary" data-action="import-run"' + (S.importing ? ' disabled' : '') + '>' + ic('i-refresh') + '<span>' + (S.importing ? 'Importing\\u2026' : (r ? 'Import again' : 'Import Brave data')) + '</span></button>' +
      '<button type="button" class="btn ghost" data-cmd="settings:open_data">' + ic('i-folder') + '<span>Open Rave data folder</span></button>' +
      '</div></div>';
    var carries = [
      'Bookmarks and folders, merged with anything you save in Rave.',
      'Browsing history, so History and address-bar suggestions pick up where Brave left off.',
      'Saved logins, sealed in Rave\\u2019s Windows DPAPI vault and offered by autofill in normal tabs.',
      'Cookies and signed-in sessions when Brave\\u2019s cookie database isn\\u2019t locked \\· close Brave completely, then import again if cookies were skipped.',
      'Your search engine and a few browsing preferences, plus custom search engines for suggestions.',
      'Installed extensions \\· copied into Rave\\u2019s extensions folder and loaded with WebView2.'
    ];
    var notCopied = [
      'Brave Sync \\· Rave has no online account or sync chain yet, so data stays on this PC.',
      'Chrome Web Store installs and extensions that need browser APIs WebView2 does not provide.',
      'Brave Rewards, Wallet, VPN, Leo AI and Talk \\· Brave services that Rave doesn\\u2019t bundle.',
      'Brave\\u2019s branding, icons and artwork \\· Rave has its own look, logo and app icon.',
      'Open tabs, tab groups, reading list and some deep browser settings \\· these don\\u2019t have a safe equivalent yet.'
    ];
    function bullets(arr, cls) {
      return '<ul class="bullet-list' + (cls ? ' ' + cls : '') + '">' + arr.map(function (t) {
        return '<li>' + ic('i-check') + '<span>' + esc(t) + '</span></li>';
      }).join('') + '</ul>';
    }
    function plainBullets(arr) {
      return '<ul class="bullet-list plain">' + arr.map(function (t) {
        return '<li>' + ic('i-warning') + '<span>' + esc(t) + '</span></li>';
      }).join('') + '</ul>';
    }
    var k = function (s) { return '<kbd>' + s + '</kbd>'; };
    var shortcuts = [
      krow('New tab', k('Ctrl') + k('T')),
      krow('New private tab', k('Ctrl') + k('Shift') + k('N')),
      krow('Close tab', k('Ctrl') + k('W')),
      krow('Reopen closed tab', k('Ctrl') + k('Shift') + k('T')),
      krow('Next / previous tab', k('Ctrl') + k('Tab') + ' / ' + k('Ctrl') + k('Shift') + k('Tab')),
      krow('Focus address bar', k('Ctrl') + k('L')),
      krow('Reload page', k('Ctrl') + k('R') + ' or ' + k('F5')),
      krow('Back / forward', k('Alt') + k('\\u2190') + ' / ' + k('Alt') + k('\\u2192')),
      krow('Home', k('Alt') + k('Home')),
      krow('Bookmark page', k('Ctrl') + k('D')),
      krow('History', k('Ctrl') + k('H')),
      krow('Bookmarks', k('Ctrl') + k('Shift') + k('O')),
      krow('Downloads', k('Ctrl') + k('J')),
      krow('Show bookmarks bar', k('Ctrl') + k('Shift') + k('B')),
      krow('Full screen', k('F11')),
      krow('Developer tools', k('F12'))
    ].join('');
    return '<div class="page">' +
      '<div class="about-hero"><div class="rave-wordmark about-wordmark" role="img" aria-label="Rave"></div>' +
      '<div><h1>Rave<span class="ver">v' + esc(S.version) + '</span></h1>' +
      '<p>A desktop browser shell written in Rust. Pages render in the WebView2 runtime that ships with Windows. Ad blocking runs Brave\u2019s adblock-rust engine with EasyList and EasyPrivacy.</p></div></div>' +
      '<div class="pill-row">' +
      '<span class="pill">' + ic('i-info', 'ic-xs') + 'Rave <b>v' + esc(S.version) + '</b></span>' +
      '<span class="pill">' + ic('i-globe', 'ic-xs') + 'WebView2 Runtime <b>' + esc(wv) + '</b></span>' +
      '<span class="pill">' + ic('i-grid', 'ic-xs') + 'Platform <b>' + esc(S.platform || 'Windows') + '</b></span>' +
      '<span class="pill">' + ic('i-shield', 'ic-xs') + 'Rust + Tao + Wry</span>' +
      '</div>' +
      (S.restart_required ? '<div class="mig warn" style="margin-bottom:16px"><div class="mig-ic">' + ic('i-warning') + '</div><div class="mig-body"><div class="mig-title">Restart recommended</div><div class="mig-text">A component changed and will be applied the next time you start Rave.</div></div></div>' : '') +
      '<div class="two-col">' + migCard +
      '<div><div class="card"><div class="card-title">What carries over</div>' + bullets(carries) + '</div>' +
      '<div class="card"><div class="card-title">What Rave doesn\\u2019t copy</div>' + plainBullets(notCopied) + '</div></div>' +
      '</div>' +
      '<div class="card"><div class="card-title">Keyboard shortcuts</div><div class="keys">' + shortcuts + '</div></div>' +
      '<div class="about-foot">Rave ' + esc(S.version) + ' \\· Built with Rust, Tao, Wry and the system WebView2 runtime.<br>' +
      '<button type="button" class="link-btn" data-action="goto-view" data-view="privacy">Privacy</button> \\· ' +
      '<button type="button" class="link-btn" data-action="goto-view" data-view="terms">Terms</button><br>' +
      'Rave is an independent project and is not affiliated with, endorsed by, or derived from Brave Software. Brave is a trademark of Brave Software, Inc.</div>' +
      '</div>';
  }

  // ------------------------------------------------------------------ view: Flags

  function flagRow(key, title, desc, control) {
    return '<div class="flag-row" data-flag-text="' + esc((key + ' ' + title + ' ' + desc).toLowerCase()) + '">' +
      '<div class="row-main"><div class="row-title">' + esc(title) + '</div><div class="row-sub">' + esc(desc) + '</div></div>' +
      '<div class="row-actions">' + control + '</div></div>';
  }
  function flagSwitch(key, on, label) {
    return '<label class="switch" title="' + esc(label) + '"><input type="checkbox" data-flag="' + key + '"' + (on ? ' checked' : '') + ' aria-label="' + esc(label) + '"><span class="track"></span></label>';
  }
  function flagSelect(key, value, opts) {
    return '<select class="select-input" data-flag="' + key + '" aria-label="' + esc(key) + '">' + opts.map(function (o) {
      return '<option value="' + o[0] + '"' + (String(value) === String(o[0]) ? ' selected' : '') + '>' + esc(o[1]) + '</option>';
    }).join('') + '</select>';
  }

  function viewFlags() {
    var f = (S.settings && S.settings.flags) || {};
    var partsOpts = [[4, '4 parts'], [8, '8 parts'], [16, '16 parts'], [32, '32 parts']];
    var minsOpts = [[1, 'After 1 minute'], [5, 'After 5 minutes'], [15, 'After 15 minutes'], [30, 'After 30 minutes']];
    return '<div class="page flags-page"><div class="page-head"><div><div class="nt-kicker">rave://flags</div><h1>Flags</h1>' +
      '<div class="sub">Experimental settings, like the flags on a Chromium browser. Changes take effect at once.</div></div>' +
      '<div class="page-actions"><button type="button" class="btn ghost" data-action="flags-reset">' + ic('i-refresh') + '<span>Reset all</span></button></div></div>' +
      '<div class="search-box flags-search">' + ic('i-search') + '<input id="flags-q" type="text" placeholder="Search flags" aria-label="Search flags" spellcheck="false" autocomplete="off"></div>' +
      '<div class="card">' +
      flagRow('parallel-downloads', 'Parallel downloads', 'Split HTTP and HTTPS downloads into parallel parts with Range requests, then join them. When off, WebView2 downloads with one stream.', flagSwitch('parallel_downloads', f.parallel_downloads !== false, 'Parallel downloads')) +
      flagRow('download-parts', 'Parallel download parts', 'Largest number of parts for one file. Small files use fewer parts, about one part per 512 KiB.', flagSelect('download_parts', f.download_parts || 32, partsOpts)) +
      flagRow('smooth-animations', 'Smooth animations', 'Fade and slide transitions for pages, menus, tabs and dialogs. Turn off to save a little CPU on slow PCs.', flagSwitch('smooth_animations', f.smooth_animations !== false, 'Smooth animations')) +
      flagRow('memory-saver-delay', 'Memory Saver delay', 'Minutes an inactive tab waits before it sleeps and frees its memory. Needs Memory Saver on in Settings.', flagSelect('memory_saver_minutes', f.memory_saver_minutes || 1, minsOpts)) +
      flagRow('favicon-service', 'Favicon service', 'Show real site icons from icons.duckduckgo.com on tabs and bookmarks. When off, Rave shows colored letter badges only and sends no host names to the icon service.', flagSwitch('favicon_service', f.favicon_service !== false, 'Favicon service')) +
      '</div>' +
      '<div class="card-note">Flags can change or move in later versions of Rave. Each change saves to your settings at once.</div></div>';
  }

  // ------------------------------------------------------------------ view dispatch

  VIEW_RENDER.newtab = viewNewtab;
  VIEW_RENDER.history = viewHistory;
  VIEW_RENDER.bookmarks = viewBookmarks;
  VIEW_RENDER.downloads = viewDownloads;
  VIEW_RENDER.passwords = viewPasswords;
  VIEW_RENDER.settings = viewSettings;
  VIEW_RENDER.flags = viewFlags;
  VIEW_RENDER.about = viewAbout;
  VIEW_RENDER.extensions = viewExtensions;
  VIEW_RENDER.privacy = viewPrivacy;
  VIEW_RENDER.terms = viewTerms;
  VIEW_RENDER.welcome = viewWelcome;

  VIEW_SIG.newtab = function () {
    return JSON.stringify({
      incog: !!S.active_incognito,
      eng: S.settings.search_engine,
      mig: S.migration,
      err: S.import_error,
      imp: !!S.importing,
      dis: !!S.settings.migration_banner_dismissed,
      ts: (S.top_sites || []).slice(0, 8)
    });
  };
  VIEW_SIG.history = function () { return 'h:' + Number(S.history_count || 0); };
  VIEW_SIG.bookmarks = function () { return JSON.stringify(S.bookmarks || []); };
  VIEW_SIG.downloads = function () { return JSON.stringify(S.downloads || []); };
  VIEW_SIG.passwords = function () { return JSON.stringify(S.passwords || []); };
  VIEW_SIG.settings = function () {
    return JSON.stringify([S.settings, S.migration, S.import_error, !!S.importing, Number(S.history_count || 0), S.version, S.update_available || null]);
  };
  VIEW_SIG.flags = function () { return JSON.stringify(S.settings.flags || {}); };
  VIEW_SIG.about = function () {
    return JSON.stringify([S.version, S.webview_version, S.platform, S.migration, S.import_error, !!S.importing, !!S.restart_required, S.update_available || null]);
  };
  VIEW_SIG.extensions = function () {
    return JSON.stringify(S.extensions || []) + '|' + (S.importing ? '1' : '0') + '|' + (S.current_host || '') + '|' + (S.adblock_site_on ? '1' : '0') + '|' + JSON.stringify(S.adblock_off_sites || []) + '|' + (S.settings.adblock_enabled ? '1' : '0') + '|' + (S.settings.shields_enabled ? '1' : '0') + '|' + (S.restart_required ? '1' : '0') + '|' + (S.adblock_lists || 0);
  };
  VIEW_SIG.privacy = function () { return String(S.version || ''); };
  VIEW_SIG.terms = function () { return String(S.version || ''); };
  VIEW_SIG.welcome = function () {
    return JSON.stringify([wizStep, S.settings.theme, S.settings.search_engine, S.migration || null, S.import_error || '', !!S.importing]);
  };

  // ------------------------------------------------------------------ view sync

  var lastTabKey = null;
  var lastTabsJson = null;
  var lastBarJson = null;
  var histNeedLoad = false;

  function currentView() {
    if (!S || S.is_web) return null;
    var v = S.view || 'newtab';
    return VIEW_RENDER[v] ? v : 'newtab';
  }

  function captureViewFocus() {
    var root = $('view-root');
    var out = { scroll: root ? root.scrollTop : 0, id: '', sel: null };
    var a = document.activeElement;
    if (root && a && a !== document.body && root.contains(a) && a.id) {
      out.id = a.id;
      try {
        if (typeof a.selectionStart === 'number') out.sel = [a.selectionStart, a.selectionEnd];
      } catch (_) {}
    }
    return out;
  }

  function restoreViewFocus(f) {
    var root = $('view-root');
    if (!root || !f) return;
    if (f.id) {
      var el = document.getElementById(f.id);
      if (el && root.contains(el)) {
        try { el.focus({ preventScroll: true }); } catch (_) { try { el.focus(); } catch (_) {} }
        if (f.sel && el.setSelectionRange) {
          try { el.setSelectionRange(f.sel[0], f.sel[1]); } catch (_) {}
        }
      }
    }
    root.scrollTop = f.scroll || 0;
  }

  function syncView(force) {
    if (!S) return;
    var root = $('view-root');
    if (!root) return;
    var v = currentView();
    var rawKey = S.active_tab_id + '|' + (v ? (S.view || 'newtab') : 'web');
    var changed = rawKey !== lastTabKey;
    if (changed) {
      lastTabKey = rawKey;
      if (modal) closeModal();
      closePopovers(false);
      omniFocused = false;
      omniDirty = false;
      revealed = {};
      resetHistory();
      histNeedLoad = false;
      viewSig = null;
      var act = document.activeElement;
      if (act && act !== document.body && root.contains(act)) {
        try { act.blur(); } catch (_) {}
      }
      root.scrollTop = 0;
      if (v === 'history') histNeedLoad = true;
    }
    if (!v) {
      viewSig = null;
      return;
    }
    if (v === 'passwords') {
      var ids = {};
      (S.passwords || []).forEach(function (p) { ids[p.id] = true; });
      for (var k in revealed) {
        if (Object.prototype.hasOwnProperty.call(revealed, k) && !ids[k]) delete revealed[k];
      }
    }
    var sig = VIEW_SIG[v] ? VIEW_SIG[v]() : '';
    var rebuilt = false;
    if (force || sig !== viewSig) {
      var f = changed ? null : captureViewFocus();
      root.innerHTML = VIEW_RENDER[v]();
      viewSig = sig;
      rebuilt = true;
      if (f) restoreViewFocus(f);
    }
    if (v === 'history') {
      var needHist = false;
      var liveCount = Number(S.history_count) || 0;
      if (histNeedLoad) needHist = true;
      else if (!rebuilt && !changed && hist.loaded && !hist.loading && hist.count !== liveCount) needHist = true;
      if (needHist) requestHistory(false);
      else if (rebuilt) renderHistoryList();
    } else if (v === 'passwords') {
      renderPasswordList();
    }
    scheduleOverlayReport();
  }

  // ------------------------------------------------------------------ state + events

  function applyChromeClasses() {
    var b = document.body.classList;
    b.toggle('bar-visible', !!(S.settings && S.settings.bookmark_bar_visible));
    b.toggle('incognito', !!S.active_incognito);
    b.toggle('is-web', !!S.is_web);
    b.toggle('no-anim', !!(S.settings && S.settings.flags && S.settings.flags.smooth_animations === false));
  }

  function onState(next) {
    if (!next || typeof next !== 'object') return;
    if (!next.settings) next.settings = {};
    S = next;
    applyChromeClasses();
    applyTheme();
    var tabsJson = JSON.stringify(S.tabs || []);
    if (tabsJson !== lastTabsJson) {
      lastTabsJson = tabsJson;
      renderTabs();
    }
    var barJson = JSON.stringify(S.bar_bookmarks || []);
    if (barJson !== lastBarJson) {
      lastBarJson = barJson;
      renderBookmarksBar();
    }
    syncToolbar();
    syncOmnibox();
    if (modal && modal.type === 'confirm-password-delete' && !(S.passwords || []).some(function (p) { return p.id === modal.id; })) {
      closeModal();
    }
    var sp = $('shields-panel');
    if (sp && !sp.hidden) syncShieldsPanel();
    var ap = $('adblock-panel');
    if (ap && !ap.hidden) syncAdblockPanel();
    syncView(false);
    scheduleOverlayReport();
  }

  function onEvent(ev) {
    if (!ev || typeof ev !== 'object') return;
    var type = ev.type;
    if (type === 'suggestions') {
      if (omniFocused && Number(ev.seq) === omniSeq) {
        suggItems = Array.isArray(ev.items) ? ev.items : [];
        if (suggSel >= suggItems.length) suggSel = suggItems.length - 1;
        if (!suggItems.length) hideSuggestions();
        else renderSuggestions();
      }
    } else if (type === 'focus-omnibox') {
      focusOmnibox();
    } else if (type === 'toast') {
      showToast(ev.message);
    } else if (type === 'startup-note') {
      showStartupNote(ev);
    } else if (type === 'update-note') {
      showUpdateNote(ev);
    } else if (type === 'history:result') {
      onHistoryResult(ev);
    } else if (type === 'history:cleared') {
      resetHistory();
      if (S && !S.is_web && currentView() === 'history') requestHistory(false);
    } else if (type === 'password:revealed') {
      if (ev.id != null) {
        revealed[ev.id] = String(ev.password == null ? '' : ev.password);
        if (S && !S.is_web && currentView() === 'passwords') renderPasswordList();
      }
    } else if (type === 'bookmark:done') {
      if (modal && (modal.type === 'bookmark-add' || modal.type === 'bookmark-edit')) closeModal();
    } else if (type === 'password:done') {
      if (modal && modal.type === 'password-add') closeModal();
    } else if (type === 'reload-view') {
      if (S && !S.is_web) {
        if (modal) closeModal();
        var rv = currentView();
        if (rv === 'history') {
          resetHistory();
          histNeedLoad = true;
        }
        if (rv === 'passwords') revealed = {};
        viewSig = null;
        syncView(true);
      }
    }
    scheduleOverlayReport();
  }

  // ------------------------------------------------------------------ modal submit

  function submitModalForm() {
    if (!modal) return;
    var m = modal;
    modalError('');
    if (m.type === 'bookmark-add' || m.type === 'bookmark-edit') {
      var urlEl = $('bm-url'), titleEl = $('bm-title'), folderEl = $('bm-folder'), barEl = $('bm-inbar');
      var url = urlEl ? urlEl.value.trim() : '';
      if (!url) {
        modalError('Enter a web address, like example.com.');
        if (urlEl) urlEl.focus();
        return;
      }
      var payload = {
        cmd: m.type === 'bookmark-edit' ? 'bookmark:update' : 'bookmark:add',
        title: titleEl ? titleEl.value : '',
        url: url,
        folder: folderEl ? folderEl.value : '',
        in_bar: !!(barEl && barEl.checked)
      };
      if (m.type === 'bookmark-edit') payload.id = m.id;
      send(payload);
      return;
    }
    if (m.type === 'password-add') {
      var originEl = $('pw-origin'), userEl = $('pw-username'), passEl = $('pw-password');
      var origin = originEl ? originEl.value.trim() : '';
      var username = userEl ? userEl.value : '';
      var password = passEl ? passEl.value : '';
      if (!origin) {
        modalError('Enter the website address, like example.com.');
        if (originEl) originEl.focus();
        return;
      }
      if (m.edit && !password) {
        modalError('Enter a new password to save.');
        if (passEl) passEl.focus();
        return;
      }
      if (!username && !password) {
        modalError('Enter a username or password first.');
        if (userEl) userEl.focus();
        return;
      }
      send({ cmd: 'passwords:add', origin: origin, username: username, password: password });
      return;
    }
    if (m.type === 'confirm-clear-history') {
      var scope = m.scope || 'all';
      closeModal();
      send({ cmd: 'history:clear', scope: scope });
      return;
    }
    if (m.type === 'confirm-password-delete') {
      if (m.id != null) send({ cmd: 'passwords:delete', id: m.id });
      // Closes when the password disappears from the next state.
      return;
    }
    if (m.type === 'confirm-ext-remove') {
      closeModal();
      if (m.id) send({ cmd: 'extensions:remove', id: m.id });
      return;
    }
  }

  // ------------------------------------------------------------------ delegated actions

  function idOf(el) {
    var n = Number(el.getAttribute('data-id'));
    return isFinite(n) && n > 0 ? n : 0;
  }

  function findBookmark(id) {
    var list = (S && S.bookmarks) || [];
    for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i];
    return null;
  }

  function findPasswordInfo(id) {
    var list = (S && S.passwords) || [];
    for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i];
    return null;
  }

  var ACTIONS = {
    'tab-close': function (el) {
      var id = idOf(el);
      if (id) send({ cmd: 'tab:close', id: id });
    },
    'tab-duplicate': function (el) {
      closePopovers(true);
      var id = idOf(el);
      if (id) send({ cmd: 'tab:duplicate', id: id });
    },
    'tab-close-others': function (el) {
      closePopovers(true);
      var id = idOf(el);
      if (id) send({ cmd: 'tab:close_others', id: id });
    },
    'tab-reopen': function () {
      closePopovers(true);
      cmd('tab:reopen');
    },
    'nav-reload': function () {
      closePopovers(true);
      cmd('nav:reload');
    },
    'copy-text': function (el) {
      closePopovers(true);
      var text = el.getAttribute('data-text') || '';
      if (text) cmdArgs('ui:copy', { text: text });
    },
    'new-incognito': function () {
      closePopovers(true);
      send({ cmd: 'tab:new', incognito: true });
    },
    'goto-view': function (el) {
      closePopovers(true);
      hideSuggestions();
      var v = el.getAttribute('data-view') || '';
      if (v) cmdArgs('nav:internal', { view: v });
    },
    'open-url': function (el) {
      closePopovers(true);
      hideSuggestions();
      var u = el.getAttribute('data-url') || '';
      if (u) cmdArgs('nav:go', { url: u });
    },
    'import-run': function () {
      closePopovers(true);
      hideSuggestions();
      cmd('import:run');
    },
    'extensions-open': function () {
      cmd('extensions:open_folder');
    },
    'extensions-refresh': function () {
      cmd('extensions:refresh');
    },
    'adblock-site-on': function (el) {
      var host = el.getAttribute('data-host') || '';
      if (host) send({ cmd: 'adblock:site', host: host, enabled: true });
    },
    'ext-remove': function (el) {
      var id = el.getAttribute('data-id') || '';
      var name = el.getAttribute('data-name') || id;
      if (id) openModal({ type: 'confirm-ext-remove', id: id, name: name });
    },
    'import-dismiss': function () {
      cmd('import:dismiss');
    },
    'bookmark-add': function () {
      closePopovers(true);
      hideSuggestions();
      openBookmarkModal(null);
    },
    'bookmark-edit': function (el) {
      var bm = findBookmark(idOf(el));
      if (bm) openBookmarkModal(bm);
    },
    'bookmark-delete': function (el) {
      var id = idOf(el);
      if (id) send({ cmd: 'bookmark:delete', id: id });
    },
    'hist-clear-toggle': function () {
      var menu = $('hist-clear-menu');
      if (!menu) return;
      if (!menu.hidden) {
        closePopovers(true);
        return;
      }
      closePopovers(true);
      hideSuggestions();
      menu.hidden = false;
      scheduleOverlayReport();
    },
    'hist-clear-scope': function (el) {
      var scope = el.getAttribute('data-scope') || 'all';
      closePopovers(true);
      openClearHistoryModal(scope);
    },
    'hist-clear-search': function () {
      clearTimeout(hist.timer);
      hist.timer = 0;
      hist.q = '';
      var inp = $('hist-q');
      if (inp) {
        inp.value = '';
        requestHistory(false);
        try { inp.focus({ preventScroll: true }); } catch (_) {}
      } else {
        requestHistory(false);
      }
    },
    'hist-load-more': function () {
      requestHistory(true);
    },
    'hist-delete': function (el) {
      var url = el.getAttribute('data-url') || '';
      if (url) cmdArgs('history:delete', { url: url });
    },
    'modal-close': function () {
      closeModal();
    },
    'toggle-pw-vis': function (el) {
      var inp = $('pw-password');
      if (!inp) return;
      var show = inp.type === 'password';
      inp.type = show ? 'text' : 'password';
      el.innerHTML = ic(show ? 'i-eye-off' : 'i-eye');
      el.title = show ? 'Hide password' : 'Show password';
      el.setAttribute('aria-label', show ? 'Hide password' : 'Show password');
    },
    'password-add': function () {
      closePopovers(true);
      hideSuggestions();
      openPasswordModal(null);
    },
    'password-edit': function (el) {
      var p = findPasswordInfo(idOf(el));
      if (p) openPasswordModal(p);
    },
    'password-reveal': function (el) {
      var id = idOf(el);
      if (!id) return;
      if (Object.prototype.hasOwnProperty.call(revealed, id)) {
        delete revealed[id];
        renderPasswordList();
      } else {
        send({ cmd: 'passwords:reveal', id: id });
      }
    },
    'password-copy': function (el) {
      var id = idOf(el);
      if (id) send({ cmd: 'passwords:copy', id: id });
    },
    'password-delete': function (el) {
      var p = findPasswordInfo(idOf(el));
      if (p) openModal({ type: 'confirm-password-delete', id: p.id, origin: p.origin, username: p.username });
    },
    'download-open': function (el) {
      var id = idOf(el);
      if (id) send({ cmd: 'downloads:open', id: id });
    },
    'download-show': function (el) {
      var id = idOf(el);
      if (id) send({ cmd: 'downloads:show', id: id });
    },
    'download-remove': function (el) {
      var id = idOf(el);
      if (id) send({ cmd: 'downloads:remove', id: id });
    },
    'downloads-clear': function () {
      cmd('downloads:clear');
    },
    'downloads-folder': function () {
      cmd('downloads:open_folder');
    },
    'set-theme': function (el) {
      var t = el.getAttribute('data-theme') || 'system';
      send({ cmd: 'settings:set', key: 'theme', value: t });
    },
    'settings-clear-history': function () {
      openClearHistoryModal('all');
    },
    'engine-remove': function (el) {
      var id = el.getAttribute('data-id') || '';
      if (id) send({ cmd: 'engines:remove', id: id });
    },
    'flags-reset': function () {
      send({ cmd: 'flags:set', key: 'parallel_downloads', value: true });
      send({ cmd: 'flags:set', key: 'download_parts', value: 32 });
      send({ cmd: 'flags:set', key: 'smooth_animations', value: true });
      send({ cmd: 'flags:set', key: 'memory_saver_minutes', value: 1 });
      send({ cmd: 'flags:set', key: 'favicon_service', value: true });
    },
    'startup-restore': function () {
      hideStartupNote();
      cmd('session:restore');
    },
    'startup-note-close': function () {
      hideStartupNote();
    },
    'update-download': function () {
      hideStartupNote();
      cmd('updates:download');
    },
    'update-check': function () {
      cmd('updates:check');
    },
    'wizard-next': function () { if (wizStep < WIZ_STEPS - 1) { wizStep++; wizRefresh(); } },
    'wizard-back': function () { if (wizStep > 0) { wizStep--; wizRefresh(); } },
    'wizard-step': function (el) { var s = Number(el.getAttribute('data-step')); if (s >= 0 && s < WIZ_STEPS) { wizStep = s; wizRefresh(); } },
    'wizard-theme': function (el) { send({ cmd: 'settings:set', key: 'theme', value: el.getAttribute('data-theme') || 'system' }); },
    'wizard-engine': function (el) { send({ cmd: 'settings:set', key: 'search_engine', value: el.getAttribute('data-engine') || 'brave' }); },
    'wizard-skip': function () { wizStep = WIZ_STEPS - 1; wizRefresh(); },
    'wizard-finish': function () { wizStep = 0; send({ cmd: 'setup:done' }); cmdArgs('nav:internal', { view: 'newtab' }); }
  };

  // ------------------------------------------------------------------ bindings

  function on(target, evt, fn, opts) {
    var el = typeof target === 'string' ? $(target) : target;
    if (el) el.addEventListener(evt, fn, opts);
  }

  function mapShortcut(e) {
    var ctrl = e.ctrlKey || e.metaKey;
    var alt = e.altKey;
    var shift = e.shiftKey;
    var key = (e.key || '').toLowerCase();
    if (ctrl && !alt) {
      if (key === 'tab') return shift ? 'prev_tab' : 'next_tab';
      if (shift) {
        if (key === 't') return 'reopen_tab';
        if (key === 'n') return 'incognito_tab';
        if (key === 'r') return 'reload';
        if (key === 'i') return 'devtools';
        if (key === 'b') return 'toggle_bookmarks_bar';
        if (key === 'o') return 'open_bookmarks';
        return '';
      }
      if (key === 't') return 'new_tab';
      if (key === 'w') return 'close_tab';
      if (key === 'l') return 'focus_omnibox';
      if (key === 'r') return 'reload';
      if (key === 'd') return 'bookmark_page';
      if (key === 'h') return 'open_history';
      if (key === 'j') return 'open_downloads';
      return '';
    }
    if (!ctrl && !alt) {
      if (e.key === 'F5') return 'reload';
      if (e.key === 'F11') return 'fullscreen';
      if (e.key === 'F12') return 'devtools';
      return '';
    }
    if (alt && !ctrl && !shift) {
      if (e.key === 'ArrowLeft') return 'back';
      if (e.key === 'ArrowRight') return 'forward';
      if (e.key === 'Home') return 'home';
    }
    return '';
  }

  function popoverMenusOpen() {
    var ids = ['app-menu', 'tab-menu', 'shields-panel', 'adblock-panel', 'hist-clear-menu'];
    for (var i = 0; i < ids.length; i++) {
      var el = $(ids[i]);
      if (el && !el.hidden) return true;
    }
    return false;
  }

  function suggestionsOpen() {
    var el = $('suggestions');
    return !!(el && !el.hidden);
  }

  function bind() {
    // ---- title bar and window controls
    on('new-tab-btn', 'click', function () { send({ cmd: 'tab:new' }); });
    on('win-min', 'click', function () { cmd('window:minimize'); });
    on('win-max', 'click', function () { cmd('window:maximize'); });
    on('win-close', 'click', function () { cmd('window:close'); });

    var lastDragAt = 0, lastDragX = 0, lastDragY = 0;
    on('drag-space', 'mousedown', function (e) {
      if (e.button !== 0) return;
      var now = Date.now();
      if (now - lastDragAt < 430 && Math.abs(e.screenX - lastDragX) < 6 && Math.abs(e.screenY - lastDragY) < 6) {
        lastDragAt = 0;
        cmd('window:maximize');
        return;
      }
      lastDragAt = now; lastDragX = e.screenX; lastDragY = e.screenY;
      cmd('window:drag');
    });
    on('tabs', 'dblclick', function (e) {
      if (e.target === $('tabs')) cmd('window:maximize');
    });
    on('tabs', 'mousedown', function (e) {
      if (e.button === 1) e.preventDefault();
    });
    on('tabs', 'wheel', function (e) {
      var host = $('tabs');
      if (!host) return;
      if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
        host.scrollLeft += e.deltaY;
        e.preventDefault();
      }
    }, { passive: false });
    on('view-root', 'wheel', function (e) {
      var track = e.target && e.target.closest ? e.target.closest('.nt-dock-track') : null;
      if (!track) return;
      if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
        track.scrollLeft += e.deltaY;
        e.preventDefault();
      }
    }, { passive: false });

    // ---- resize handles (chrome owns the frame)
    var rhs = document.querySelectorAll('#resize-handles .rh');
    for (var ri = 0; ri < rhs.length; ri++) {
      rhs[ri].addEventListener('mousedown', function (e) {
        if (e.button !== 0) return;
        e.preventDefault();
        var edge = this.getAttribute('data-edge');
        if (edge) cmdArgs('window:resize', { edge: edge });
      });
    }

    // ---- toolbar
    on('btn-back', 'click', function () { cmd('nav:back'); });
    on('btn-forward', 'click', function () { cmd('nav:forward'); });
    on('btn-reload', 'click', function () { cmd('nav:reload'); });
    on('btn-newtab', 'click', function () { send({ cmd: 'tab:new' }); });
    on('btn-history', 'click', function () { cmdArgs('nav:internal', { view: 'history' }); });
    on('btn-downloads', 'click', function () { cmdArgs('nav:internal', { view: 'downloads' }); });
    on('btn-menu', 'click', function () { toggleAppMenu(); });
    on('site-shield', 'click', function () { toggleShieldsPanel(); });
    on('btn-ext', 'click', function () { cmdArgs('nav:internal', { view: 'extensions' }); });
    on('btn-adblock', 'click', function () { toggleAdblockPanel(); });
    on('ombi-star', 'click', function () { if (S && S.is_web) cmd('bookmark:toggle'); });
    on('bm-all', 'click', function () { cmdArgs('nav:internal', { view: 'bookmarks' }); });

    // ---- favicon images: hide the letter fallback when a real icon loads, drop broken icons
    document.addEventListener('load', function (e) {
      var t = e.target;
      if (t && t.classList && t.classList.contains('fav-img') && t.parentNode) t.parentNode.classList.add('has-img');
    }, true);
    document.addEventListener('error', function (e) {
      var t = e.target;
      if (t && t.classList && t.classList.contains('fav-img') && t.parentNode) t.parentNode.removeChild(t);
    }, true);

    // ---- modal backdrop
    on('modal-backdrop', 'mousedown', function (e) {
      if (e.target === this) closeModal();
    });
    on('suggestions', 'mousedown', function (e) { e.preventDefault(); });

    // ---- omnibox
    var inp = $('omnibox-input');
    var guardSelectUntil = 0;
    on(inp, 'focus', function () {
      omniFocused = true;
      omniDirty = false;
      var ob = $('omnibox');
      if (ob) ob.classList.add('focus');
      guardSelectUntil = Date.now() + 220;
      try { inp.select(); } catch (_) {}
      setTimeout(function () {
        if (omniFocused && document.activeElement === inp) {
          try { inp.select(); } catch (_) {}
        }
      }, 0);
    });
    on(inp, 'mouseup', function (e) {
      if (Date.now() < guardSelectUntil) {
        e.preventDefault();
        try { inp.select(); } catch (_) {}
      }
    });
    on(inp, 'blur', function () {
      omniFocused = false;
      omniDirty = false;
      var ob = $('omnibox');
      if (ob) ob.classList.remove('focus');
      hideSuggestions();
      syncOmnibox();
    });
    on(inp, 'input', function () {
      omniDirty = true;
      var text = inp.value;
      if (!text.trim()) { hideSuggestions(); return; }
      requestSuggestions(text);
    });
    on(inp, 'keydown', function (e) {
      if (e.isComposing) return;
      var open = suggestionsOpen() && suggItems.length > 0;
      if (e.key === 'ArrowDown') {
        if (open) {
          e.preventDefault();
          suggSel = (suggSel + 1) % suggItems.length;
          renderSuggestions();
        }
      } else if (e.key === 'ArrowUp') {
        if (open) {
          e.preventDefault();
          suggSel = suggSel <= 0 ? suggItems.length - 1 : suggSel - 1;
          renderSuggestions();
        }
      } else if (e.key === 'Enter') {
        e.preventDefault();
        if (open && suggSel >= 0 && suggItems[suggSel]) { openSuggestionIndex(suggSel); return; }
        var text = inp.value.trim();
        if (text) finishOmnibox({ cmd: 'nav:input', text: text });
      } else if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        if (open) { hideSuggestions(); return; }
        omniDirty = false;
        omniFocused = false;
        inp.blur();
      }
    });

    // ---- outside click closes popovers / suggestions (capture phase so it runs before click handlers)
    document.addEventListener('mousedown', function (e) {
      var t = e.target;
      if (!t || !t.closest) return;
      var inPop = !!t.closest('#app-menu, #tab-menu, #shields-panel, #adblock-panel, #hist-clear-menu');
      var onToggle = !!t.closest('#btn-menu, #site-shield, #btn-adblock, #hist-clear-btn');
      if (!inPop && !onToggle) closePopovers(true);
      if (inPop || onToggle) return;
      if (t.closest('#omnibox-wrap, #suggestions')) return;
      if (suggestionsOpen()) hideSuggestions();
    }, true);

    // ---- window loses focus: close transient chrome UI
    window.addEventListener('blur', function () {
      closePopovers(true);
      hideSuggestions();
      if (omniFocused) {
        omniFocused = false;
        omniDirty = false;
        var ob = $('omnibox');
        if (ob) ob.classList.remove('focus');
        if (inp && document.activeElement === inp) {
          try { inp.blur(); } catch (_) {}
        }
      }
    });

    // ---- resize
    window.addEventListener('resize', function () {
      closePopovers(false);
      scheduleOverlayReport();
    });

    // ---- clicks
    document.addEventListener('click', function (e) {
      var t = e.target;
      if (!t || !t.closest) return;
      var actionEl = t.closest('[data-action]');
      if (actionEl) {
        var act = actionEl.getAttribute('data-action');
        if (act === 'pick-suggestion') {
          e.preventDefault();
          openSuggestionIndex(Number(actionEl.getAttribute('data-index')));
          return;
        }
        var fn = ACTIONS[act];
        if (fn) { fn(actionEl, e); return; }
      }
      var cmdEl = t.closest('[data-cmd]');
      if (cmdEl) {
        closePopovers(true);
        hideSuggestions();
        var c = cmdEl.getAttribute('data-cmd') || '';
        if (c) cmd(c);
        return;
      }
      var navEl = t.closest('[data-nav]');
      if (navEl) {
        closePopovers(true);
        hideSuggestions();
        var v = navEl.getAttribute('data-nav') || '';
        if (v) cmdArgs('nav:internal', { view: v });
        return;
      }
      var tabEl = t.closest('.tab[data-tab-id]');
      if (tabEl) {
        var tid = Number(tabEl.getAttribute('data-tab-id'));
        if (tid && S && S.active_tab_id !== tid) cmdArgs('tab:activate', { id: tid });
        return;
      }
      if (t.closest('#omnibox') && !t.closest('button') && inp) inp.focus();
    });

    // ---- forms
    document.addEventListener('submit', function (e) {
      var form = e.target;
      if (!form || !form.id) return;
      if (form.id === 'nt-search-form') {
        e.preventDefault();
        var si = form.querySelector('input');
        var q = si ? si.value.trim() : '';
        if (q) send({ cmd: 'nav:input', text: q });
        return;
      }
      if (form.id === 'ext-add-form') {
        e.preventDefault();
        var ep = $('ext-path');
        var epv = ep ? ep.value.trim() : '';
        if (!epv) { if (ep) ep.focus(); showToast('Enter the path to an extension folder or .zip file'); return; }
        send({ cmd: 'extensions:add', path: epv });
        return;
      }
      if (form.id === 'ext-store-form') {
        e.preventDefault();
        var es = $('ext-store');
        var esv = es ? es.value.trim() : '';
        if (!esv) { if (es) es.focus(); showToast('Paste a Chrome Web Store link or extension ID'); return; }
        send({ cmd: 'extensions:store', input: esv });
        return;
      }
      if (form.id === 'engine-add-form') {
        e.preventDefault();
        var ne = $('eng-name'), ue = $('eng-url');
        var n = ne ? ne.value.trim() : '', u = ue ? ue.value.trim() : '';
        if (!n) { if (ne) ne.focus(); showToast('Enter a name for the search engine'); return; }
        if (!u) { if (ue) ue.focus(); showToast('Enter a search URL with %s, like https://example.com/search?q=%s'); return; }
        send({ cmd: 'engines:add', name: n, url: u });
        return;
      }
      if (form.id === 'modal-form') {
        e.preventDefault();
        submitModalForm();
      }
    });

    // ---- settings controls (settings page + shields panel)
    document.addEventListener('change', function (e) {
      var t = e.target;
      if (!t) return;
      if (t.id === 'set-engine') {
        send({ cmd: 'settings:set', key: 'search_engine', value: t.value });
        return;
      }
      if (t.id === 'ab-site-chk' || t.id === 'ext-site-adblock') {
        if (S && S.current_host) send({ cmd: 'adblock:site', host: S.current_host, enabled: !!t.checked });
        return;
      }
      if (t.id === 'ab-global-chk') {
        send({ cmd: 'settings:set', key: 'adblock_enabled', value: !!t.checked });
        return;
      }
      var extToggle = t.getAttribute && t.getAttribute('data-ext-toggle');
      if (extToggle) {
        send({ cmd: 'extensions:toggle', id: extToggle, enabled: !!t.checked });
        return;
      }
      var fkey = t.getAttribute && t.getAttribute('data-flag');
      if (fkey) {
        var fval = t.type === 'checkbox' ? !!t.checked : t.value;
        send({ cmd: 'flags:set', key: fkey, value: fval });
        return;
      }
      var key = t.getAttribute && t.getAttribute('data-setting');
      if (key) {
        var value = t.type === 'checkbox' ? !!t.checked : t.value;
        send({ cmd: 'settings:set', key: key, value: value });
      }
    });

    // ---- history search
    document.addEventListener('input', function (e) {
      var t = e.target;
      if (!t) return;
      if (t.id === 'flags-q') {
        var fq = t.value.trim().toLowerCase();
        var rows = document.querySelectorAll('.flag-row');
        for (var fi = 0; fi < rows.length; fi++) {
          var txt = rows[fi].getAttribute('data-flag-text') || '';
          rows[fi].hidden = !!fq && txt.indexOf(fq) === -1;
        }
        return;
      }
      if (t.id !== 'hist-q') return;
      clearTimeout(hist.timer);
      hist.q = t.value;
      hist.timer = setTimeout(function () {
        hist.timer = 0;
        if (S && !S.is_web && currentView() === 'history') requestHistory(false);
      }, 140);
    });

    // ---- global keyboard: Escape priority, shortcuts
    document.addEventListener('keydown', function (e) {
      if (e.defaultPrevented || e.isComposing) return;
      var t = e.target;
      if (t && t.id === 'hist-q' && e.key === 'Enter') {
        e.preventDefault();
        clearTimeout(hist.timer);
        hist.timer = 0;
        hist.q = t.value;
        if (S && !S.is_web && currentView() === 'history') requestHistory(false);
        return;
      }
      if (e.key === 'Escape') {
        if (modal) { e.preventDefault(); closeModal(); return; }
        if (popoverMenusOpen()) { e.preventDefault(); closePopovers(true); return; }
        if (suggestionsOpen()) { e.preventDefault(); hideSuggestions(); return; }
        if (S && S.is_fullscreen) { e.preventDefault(); send({ cmd: 'shortcut', action: 'exit_fullscreen' }); return; }
        return;
      }
      var act = mapShortcut(e);
      if (!act) return;
      e.preventDefault();
      send({ cmd: 'shortcut', action: act });
    });

    // ---- tabs: middle click closes, right click opens menu
    document.addEventListener('auxclick', function (e) {
      if (e.button !== 1) return;
      var t = e.target;
      if (!t || !t.closest) return;
      var tabEl = t.closest('.tab[data-tab-id]');
      if (tabEl) {
        e.preventDefault();
        var id = Number(tabEl.getAttribute('data-tab-id'));
        if (id) send({ cmd: 'tab:close', id: id });
      }
    });
    document.addEventListener('contextmenu', function (e) {
      var t = e.target;
      if (!t || !t.closest) return;
      var tabEl = t.closest('.tab[data-tab-id]');
      if (tabEl) {
        e.preventDefault();
        var tab = findTab(Number(tabEl.getAttribute('data-tab-id')));
        if (tab) openTabMenu(tab, e.clientX, e.clientY);
      }
    });

    // ---- overlay geometry reporting
    if (window.MutationObserver) {
      var mo = new MutationObserver(function () { scheduleOverlayReport(); });
      mo.observe(document.body, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter: ['hidden', 'style', 'class']
      });
    }
    window.addEventListener('scroll', scheduleOverlayReport, true);
    document.addEventListener('transitionend', scheduleOverlayReport, true);

    // ---- system theme tracking
    if (window.matchMedia) {
      var mq = window.matchMedia('(prefers-color-scheme: dark)');
      sysDark = !!mq.matches;
      var onMq = function (e) {
        sysDark = !!e.matches;
        applyTheme();
        scheduleOverlayReport();
      };
      if (mq.addEventListener) mq.addEventListener('change', onMq);
      else if (mq.addListener) mq.addListener(onMq);
    }
  }

  // ------------------------------------------------------------------ boot

  function boot() {
    if (booted) return;
    booted = true;
    try {
      bind();
    } catch (err) {
      if (window.console && console.error) console.error('Rave bind failed', err);
    }
    window.rave = { onState: onState, event: onEvent };
    send({ cmd: 'ui:ready' });
  }

  boot();
})();
