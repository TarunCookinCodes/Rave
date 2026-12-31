/* Rave content-frame helper. Injected at document start into the main frame of every
   page WebView. Keeps the browser-shell features working while a site has focus. */
(function () {
  'use strict';
  if (window.top !== window) return;
  if (window.__raveInjected) return;
  try {
    Object.defineProperty(window, '__raveInjected', { value: true, enumerable: false });
  } catch (_) {
    window.__raveInjected = true;
  }

  var post = function (obj) {
    try {
      if (window.ipc && window.ipc.postMessage) window.ipc.postMessage(JSON.stringify(obj));
    } catch (_) {}
  };

  // ------------------------------------------------------------------ shortcuts
  function shortcutFor(e) {
    if (e.isComposing || e.keyCode === 229) return null;
    var ctrl = e.ctrlKey || e.metaKey;
    var shift = e.shiftKey;
    var alt = e.altKey;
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
        return null;
      }
      if (key === 't') return 'new_tab';
      if (key === 'w') return 'close_tab';
      if (key === 'l') return 'focus_omnibox';
      if (key === 'r') return 'reload';
      if (key === 'd') return 'bookmark_page';
      if (key === 'h') return 'open_history';
      if (key === 'j') return 'open_downloads';
      if (key === '=' || key === '+' || e.key === '+' || e.key === '=') return 'zoom_in';
      if (key === '-' || e.key === '-') return 'zoom_out';
      if (key === '0') return 'zoom_reset';
      return null;
    }
    if (ctrl && alt && !shift) {
      if (key === 'c') return 'copy_url';
      if (key === 'd') return 'duplicate_tab';
      if (key === 'w') return 'close_other_tabs';
      if (key === 'r') return 'rave_reader';
      if (key === 'm') return 'rave_dark';
      return null;
    }
    if (!ctrl && !alt) {
      if (e.key === 'F5') return 'reload';
      if (e.key === 'F11') return 'fullscreen';
      if (e.key === 'F12') return 'devtools';
      return null;
    }
    if (alt && !ctrl && !shift) {
      if (e.key === 'ArrowLeft') return 'back';
      if (e.key === 'ArrowRight') return 'forward';
      if (e.key === 'Home') return 'home';
    }
    return null;
  }

  window.addEventListener('keydown', function (e) {
    if (e.key === 'Escape' && readerOverlay) {
      e.preventDefault();
      e.stopPropagation();
      dismissReader();
      return;
    }
    var action = shortcutFor(e);
    if (!action) return;
    if (action === 'rave_reader' || action === 'rave_dark') {
      e.preventDefault();
      e.stopPropagation();
      if (action === 'rave_reader') toggleReader();
      else toggleDark();
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    post({ type: 'shortcut', action: action });
  }, true);

  // ------------------------------------------------------- mouse back/forward
  var xnav = 0;
  window.addEventListener('mousedown', function (e) {
    if (e.button === 3 || e.button === 4) {
      xnav = e.button;
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);
  window.addEventListener('mouseup', function (e) {
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
      e.stopPropagation();
      if (xnav === e.button) {
        xnav = 0;
        post({ type: 'shortcut', action: e.button === 3 ? 'back' : 'forward' });
      }
    }
  }, true);
  window.addEventListener('auxclick', function (e) {
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);

  // --------------------------------------------------- fullscreen video (immersive)
  // When a video (or any element) goes fullscreen we tell the shell so it can
  // hide all browser chrome and show only the content.
  var fsOn = false;
  function reportFs() {
    var el = document.fullscreenElement || document.webkitFullscreenElement;
    var on = !!el;
    if (on !== fsOn) {
      fsOn = on;
      post({ type: 'video:fs', on: on });
    }
  }
  document.addEventListener('fullscreenchange', reportFs, true);
  document.addEventListener('webkitfullscreenchange', reportFs, true);
  document.addEventListener('webkitbeginfullscreen', reportFs, true);
  document.addEventListener('webkitendfullscreen', reportFs, true);

  // ----------------------------------------------------------- resize strips
  var resizeRoot = null;
  function installResize() {
    if (!document.documentElement) return;
    if (resizeRoot && resizeRoot.isConnected) return;
    var root = document.createElement('div');
    root.id = '__rave_resize_root';
    root.setAttribute('aria-hidden', 'true');
    root.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;';
    var defs = [
      ['w', 'left:0;top:0;bottom:0;width:4px;cursor:ew-resize;'],
      ['e', 'right:0;top:0;bottom:0;width:4px;cursor:ew-resize;'],
      ['s', 'left:0;right:0;bottom:0;height:4px;cursor:ns-resize;'],
      ['sw', 'left:0;bottom:0;width:12px;height:12px;cursor:nesw-resize;z-index:2;'],
      ['se', 'right:0;bottom:0;width:12px;height:12px;cursor:nwse-resize;z-index:2;']
    ];
    defs.forEach(function (d) {
      var el = document.createElement('div');
      el.setAttribute('data-rave-edge', d[0]);
      el.style.cssText = 'position:fixed;' + d[1] + 'pointer-events:auto;';
      el.addEventListener('mousedown', function (e) {
        if (e.button !== 0) return;
        e.preventDefault();
        e.stopPropagation();
        post({ type: 'window:resize', edge: d[0] });
      }, true);
      root.appendChild(el);
    });
    (document.body || document.documentElement).appendChild(root);
    resizeRoot = root;
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', installResize, { once: true });
  }
  installResize();
  setInterval(installResize, 2000);

  // ---------------------------------------------------------------- autofill
  var autofill = (function () {
    var state = {
      origin: '',
      matches: [],
      index: 0,
      target: null,
      dismissedKey: '',
      lastKey: '',
      lastQuery: 0,
      host: null,
      shadow: null,
      pill: null,
      subEl: null,
      nextBtn: null
    };

    function originNow() {
      try {
        return (location.protocol === 'http:' || location.protocol === 'https:') ? location.origin : '';
      } catch (_) {
        return '';
      }
    }
    function pageKey() {
      try {
        return location.origin + location.pathname;
      } catch (_) {
        return '';
      }
    }
    function visible(el) {
      if (!el || !el.isConnected) return false;
      var r = el.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) return false;
      var cs = getComputedStyle(el);
      if (cs.visibility === 'hidden' || cs.display === 'none' || parseFloat(cs.opacity) === 0) return false;
      return true;
    }
    function passwordFields() {
      var list = document.querySelectorAll('input[type="password"]');
      var out = [];
      for (var i = 0; i < list.length; i++) {
        if (!list[i].disabled && visible(list[i])) out.push(list[i]);
      }
      return out;
    }
    function setNativeValue(el, value) {
      var desc = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
      try {
        if (desc && desc.set) desc.set.call(el, value);
        else el.value = value;
      } catch (_) {
        try { el.value = value; } catch (__) {}
      }
      try {
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      } catch (_) {}
    }
    function findUsernameField(pwd) {
      var scope = pwd.form || document;
      var nodes = scope.querySelectorAll('input');
      var best = null;
      for (var i = 0; i < nodes.length; i++) {
        var el = nodes[i];
        if (el === pwd || el.disabled) continue;
        var type = (el.getAttribute('type') || 'text').toLowerCase();
        if (type !== 'text' && type !== 'email' && type !== 'tel') continue;
        var ac = (el.getAttribute('autocomplete') || '').toLowerCase();
        if (ac.indexOf('one-time-code') !== -1) continue;
        if (!visible(el)) continue;
        // Must come before the password field in document order.
        if (!(el.compareDocumentPosition(pwd) & Node.DOCUMENT_POSITION_FOLLOWING)) continue;
        best = el;
      }
      return best;
    }
    function ensureUI() {
      if (state.host && state.host.isConnected) return;
      var host = document.createElement('div');
      host.id = '__rave_autofill_host';
      host.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:0;height:0;z-index:2147483646;pointer-events:none;';
      var shadow = host.attachShadow({ mode: 'closed' });
      shadow.innerHTML =
        '<style>' +
        '.pill{position:fixed;right:20px;bottom:20px;display:flex;align-items:center;gap:10px;padding:8px 10px 8px 10px;' +
        'border-radius:14px;background:#1b1d28;color:#f2f3fa;font:13px/1.25 "Segoe UI",system-ui,-apple-system,sans-serif;' +
        'box-shadow:0 12px 32px rgba(0,0,0,.38),0 2px 6px rgba(0,0,0,.28);pointer-events:auto;max-width:360px;' +
        'border:1px solid rgba(255,255,255,.10);box-sizing:border-box;text-align:left;letter-spacing:normal;}' +
        '.pill[hidden]{display:none;}' +
        '.mark{flex:0 0 auto;width:28px;height:28px;border-radius:8px;display:flex;align-items:center;justify-content:center;' +
        'background:linear-gradient(135deg,#6d5efc,#b95cff 50%,#ff5c9a);color:#fff;font-weight:700;font-size:14px;}' +
        '.meta{min-width:0;flex:1 1 auto;padding-right:2px;}' +
        '.t{font-size:11px;font-weight:600;letter-spacing:.04em;text-transform:uppercase;color:#b9bdd3;}' +
        '.s{font-size:13px;color:#ffffff;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:190px;margin-top:1px;}' +
        'button{all:unset;box-sizing:border-box;cursor:pointer;font:600 13px/1 "Segoe UI",system-ui,sans-serif;text-align:center;}' +
        '.fill{padding:7px 14px;border-radius:9px;background:linear-gradient(135deg,#6d5efc,#c25cff 55%,#ff5c9a);color:#fff;}' +
        '.fill:hover{filter:brightness(1.1);}' +
        '.next,.x{width:26px;height:26px;border-radius:8px;color:#c9cde0;display:flex;align-items:center;justify-content:center;font-size:14px;}' +
        '.next:hover,.x:hover{background:rgba(255,255,255,.10);color:#fff;}' +
        '.next[hidden]{display:none;}' +
        '</style>' +
        '<div class="pill" hidden>' +
        '<div class="mark">R</div>' +
        '<div class="meta"><div class="t">Saved login with Rave</div><div class="s"></div></div>' +
        '<button class="fill" type="button">Fill</button>' +
        '<button class="next" type="button" title="Use another saved login" hidden>\u21c4</button>' +
        '<button class="x" type="button" title="Dismiss" aria-label="Dismiss">\u2715</button>' +
        '</div>';
      (document.documentElement || document.body).appendChild(host);
      state.host = host;
      state.shadow = shadow;
      state.pill = shadow.querySelector('.pill');
      state.subEl = shadow.querySelector('.s');
      state.nextBtn = shadow.querySelector('.next');
      shadow.querySelector('.fill').addEventListener('click', function (e) {
        e.preventDefault();
        e.stopPropagation();
        fill();
      });
      state.nextBtn.addEventListener('click', function (e) {
        e.preventDefault();
        e.stopPropagation();
        if (!state.matches.length) return;
        state.index = (state.index + 1) % state.matches.length;
        render();
      });
      shadow.querySelector('.x').addEventListener('click', function (e) {
        e.preventDefault();
        e.stopPropagation();
        state.dismissedKey = pageKey();
        hide();
      });
    }
    function render() {
      if (!state.subEl) return;
      var m = state.matches[state.index];
      if (!m) return;
      var name = m.username && m.username.length ? m.username : '(no username)';
      if (state.matches.length > 1) name += '  \u00b7  ' + (state.index + 1) + ' of ' + state.matches.length;
      state.subEl.textContent = name;
      if (state.nextBtn) state.nextBtn.hidden = state.matches.length <= 1;
    }
    function hide() {
      if (state.pill) state.pill.hidden = true;
    }
    function fill() {
      var m = state.matches[state.index];
      if (!m) return;
      var pwd = state.target;
      if (!pwd || !visible(pwd) || (pwd.getAttribute('type') || '').toLowerCase() !== 'password') {
        var fields = passwordFields();
        pwd = fields.length ? fields[0] : null;
      }
      if (!pwd) { hide(); return; }
      var user = findUsernameField(pwd);
      if (user && typeof m.username === 'string') setNativeValue(user, m.username);
      setNativeValue(pwd, m.password);
      try { pwd.focus({ preventScroll: true }); } catch (_) { try { pwd.focus(); } catch (__) {} }
      hide();
    }
    function query(force) {
      var origin = originNow();
      if (!origin) return;
      // Cheap existence check: passwordFields() forces layout, so use it only for UI.
      if (!document.querySelector('input[type="password"]')) return;
      var now = Date.now();
      if (!force && now - state.lastQuery < 700) return;
      state.lastQuery = now;
      post({ type: 'autofill:query', origin: origin });
    }
    function receive(payload) {
      if (!payload || typeof payload.origin !== 'string' || typeof location === 'undefined') return;
      if (payload.origin !== originNow()) return;
      var list = [];
      var raw = payload.matches;
      if (Object.prototype.toString.call(raw) === '[object Array]') {
        for (var i = 0; i < raw.length && list.length < 10; i++) {
          var m = raw[i];
          if (m && typeof m.username === 'string' && typeof m.password === 'string' && m.password.length > 0) {
            list.push({ username: m.username, password: m.password });
          }
        }
      }
      state.origin = payload.origin;
      state.matches = list;
      state.index = 0;
      if (!list.length) { hide(); return; }
      if (passwordFields().length === 0) { hide(); return; }
      if (state.dismissedKey && state.dismissedKey === pageKey()) return;
      ensureUI();
      render();
      if (state.pill) state.pill.hidden = false;
    }

    // Triggers. All of these are cheap; IPC only happens when a visible password field exists.
    document.addEventListener('focusin', function (e) {
      var t = e.target;
      if (!t || !t.tagName || t.tagName !== 'INPUT') return;
      var type = (t.getAttribute('type') || 'text').toLowerCase();
      if (type === 'password') {
        state.target = t;
        query(false);
      } else if (type === 'text' || type === 'email' || type === 'tel') {
        query(false);
      }
    }, true);
    document.addEventListener('DOMContentLoaded', function () { query(true); }, true);
    window.addEventListener('load', function () { query(true); }, true);
    window.addEventListener('popstate', function () {
      state.target = null;
      query(false);
    }, true);
    window.addEventListener('hashchange', function () { query(false); }, true);

    var sawPasswordOnPage = false;
    setInterval(function () {
      var key = pageKey();
      if (key !== state.lastKey) {
        state.lastKey = key;
        state.dismissedKey = '';
        sawPasswordOnPage = false;
        state.target = null;
        hide();
      }
      if (state.origin && originNow() && originNow() !== state.origin) {
        state.origin = '';
        state.matches = [];
        hide();
      }
      // No layout work on the timer: only look for a password field that appeared later.
      if (!sawPasswordOnPage && document.querySelector('input[type="password"]')) {
        sawPasswordOnPage = true;
        query(true);
      }
    }, 900);

    return { receive: receive };
  })();

  // ------------------------------------------------- Chrome Web Store: Add to Rave
  (function () {
    var host = location.hostname || '';
    var onStore = /(^|\.)chromewebstore\.google\.com$/.test(host) || (host === 'chrome.google.com' && location.pathname.indexOf('/webstore') === 0);
    if (!onStore) return;
    var pending = '';
    var installed = '';
    var marked = [];

    function storeId() {
      var m = (location.pathname || '').match(/\/detail\/(?:[^/]+\/)?([a-p]{32})(?:\/|$)/);
      return m ? m[1] : '';
    }
    function setLabel(el, label) {
      var walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT, null);
      var hit = null, n;
      while ((n = walker.nextNode())) {
        if (n.nodeValue && n.nodeValue.trim()) hit = n;
      }
      if (hit) hit.nodeValue = label;
    }
    function setAll(label) {
      marked = marked.filter(function (el) { return el.isConnected; });
      for (var i = 0; i < marked.length; i++) setLabel(marked[i], label);
    }
    function mark(el) {
      if (!el || el.getAttribute('data-rave-add') === '1') return;
      var txt = (el.textContent || '').replace(/\s+/g, ' ').trim();
      if (txt !== 'Add to Chrome' && txt !== 'Add to Desktop') return;
      el.setAttribute('data-rave-add', '1');
      marked.push(el);
      setLabel(el, 'Add to Rave');
      el.addEventListener('click', function (e) {
        var id = storeId();
        if (!id) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        if (installed === id) return;
        if (pending === id) return;
        pending = id;
        setAll('Adding to Rave\u2026');
        post({ type: 'extensions:store_install', id: id });
        setTimeout(function () {
          if (pending === id) { pending = ''; setAll('Add to Rave'); }
        }, 90000);
      }, true);
    }
    function scan(root) {
      if (!root || !root.querySelectorAll) return;
      var nodes;
      try { nodes = root.querySelectorAll('button, a, [role="button"], cr-button'); } catch (_) { return; }
      for (var i = 0; i < nodes.length; i++) {
        var el = nodes[i];
        if (el.shadowRoot) scan(el.shadowRoot);
        mark(el);
      }
    }
    window.__raveStoreResult = function (res) {
      if (!res || !res.id || res.id !== pending) return;
      pending = '';
      if (res.ok) {
        installed = res.id;
        setAll('Added to Rave');
      } else {
        setAll('Add to Rave');
      }
    };
    setInterval(function () {
      if (document.body && storeId()) scan(document);
    }, 800);
    if (document.readyState !== 'loading') scan(document);
  })();

  // ------------------------------------------------------- reader + dark mode
  var DARK_KEY = '__rave_dark';
  var darkStyleEl = null;

  function darkWanted() {
    try { return localStorage.getItem(DARK_KEY) === '1'; } catch (_) { return false; }
  }

  function applyDark(on) {
    if (darkStyleEl && darkStyleEl.parentNode) { darkStyleEl.parentNode.removeChild(darkStyleEl); darkStyleEl = null; }
    if (!on) return;
    darkStyleEl = document.createElement('style');
    darkStyleEl.id = '__rave_dark_style';
    darkStyleEl.textContent =
      'html{background-color:#121417!important;color-scheme:dark!important;}' +
      'html{filter:invert(1) hue-rotate(180deg);}' +
      'img,picture,video,canvas,iframe,object,embed,map{filter:invert(1) hue-rotate(180deg)!important;}';
    (document.head || document.documentElement).appendChild(darkStyleEl);
  }

  function toggleDark() {
    var on = !darkWanted();
    try { localStorage.setItem(DARK_KEY, on ? '1' : '0'); } catch (_) {}
    applyDark(on);
    if (typeof console !== 'undefined') console.log('Rave dark mode ' + (on ? 'on' : 'off'));
  }

  function applyStoredDark() {
    if (darkWanted()) applyDark(true);
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', applyStoredDark, { once: true });
  } else {
    applyStoredDark();
  }

  var readerOverlay = null;

  function dismissReader() {
    if (readerOverlay && readerOverlay.parentNode) readerOverlay.parentNode.removeChild(readerOverlay);
    if (readerOverlay && readerOverlay._close && readerOverlay._close.parentNode) {
      readerOverlay._close.parentNode.removeChild(readerOverlay._close);
    }
    readerOverlay = null;
  }

  function pickArticle() {
    var sel = ['article', '[role=main]', 'main', '.post-content', '.article-body', '.entry-content', '.markdown-body'];
    for (var i = 0; i < sel.length; i++) {
      var el = document.querySelector(sel[i]);
      if (el && (el.innerText || '').length > 400) return el;
    }
    // score elements by text density
    var best = null, bestScore = 0;
    var all = document.body ? document.body.querySelectorAll('div,section') : [];
    for (var j = 0; j < all.length && j < 2000; j++) {
      var e2 = all[j];
      if (e2.id === '__rave_reader_overlay') continue;
      var txt = (e2.innerText || '').trim();
      if (txt.length < 600) continue;
      var links = 0;
      var as = e2.querySelectorAll('a');
      for (var k = 0; k < as.length; k++) links += (as[k].innerText || '').length;
      var score = txt.length - 3 * links;
      if (score > bestScore) { bestScore = score; best = e2; }
    }
    return best;
  }

  function sanitizeClone(src) {
    var clone = src.cloneNode(true);
    var drop = ['script', 'style', 'noscript', 'iframe', 'form', 'nav', 'header', 'footer', 'svg', 'link'];
    for (var i = 0; i < drop.length; i++) {
      var list = clone.querySelectorAll(drop[i]);
      for (var j = list.length - 1; j >= 0; j--) list[j].remove();
    }
    var all = clone.querySelectorAll('*');
    for (var k = all.length - 1; k >= 0; k--) {
      var el = all[k];
      var attrs = el.attributes;
      for (var a = attrs.length - 1; a >= 0; a--) {
        var n = attrs[a].name.toLowerCase();
        if (n.indexOf('on') === 0 || n === 'srcset' || n === 'style' || n === 'id' || n.indexOf('data-') === 0) {
          el.removeAttribute(attrs[a].name);
        }
      }
      if (el.tagName === 'IMG') {
        var s = el.getAttribute('src') || '';
        if (!/^https?:|^data:/.test(s)) el.remove();
      }
      if (!el.textContent || el.textContent.trim() === '') {
        if (!['IMG', 'BR', 'HR'].includes(el.tagName) && !el.querySelector('img')) el.remove();
      }
    }
    return clone;
  }

  function toggleReader() {
    if (readerOverlay) {
      dismissReader();
      return;
    }
    var art = pickArticle();
    var words = 0;
    var text = '';
    if (art) {
      text = art.innerText || '';
      words = text.split(/\s+/).length;
    }
    var mins = Math.max(1, Math.round(words / 225));
    var light = true;
    try { light = !window.matchMedia('(prefers-color-scheme: dark)').matches; } catch (_) {}

    readerOverlay = document.createElement('div');
    readerOverlay.id = '__rave_reader_overlay';
    readerOverlay.style.cssText = 'position:fixed;inset:0;z-index:2147483647;overflow-y:auto;' +
      'background:' + (light ? '#fafaf5' : '#17181c') + ';color:' + (light ? '#1f2328' : '#e8e6e1') + ';' +
      'font:400 19px/1.65 Georgia,"Times New Roman",serif;';
    readerOverlay.setAttribute('tabindex', '-1');

    var head = document.createElement('div');
    head.style.cssText = 'max-width:720px;margin:0 auto;padding:48px 24px 0;' +
      'font:600 12px/1.5 "Segoe UI",system-ui,sans-serif;text-transform:uppercase;letter-spacing:.08em;' +
      'color:' + (light ? '#6b7280' : '#9ca3af') + ';';
    head.innerHTML = 'Rave Reader &nbsp;·&nbsp; ' + (document.title || location.hostname || '') +
      ' &nbsp;·&nbsp; ~' + mins + ' min read';

    var closeBtn = document.createElement('button');
    closeBtn.textContent = '\u2715 Close';
    closeBtn.setAttribute('aria-label', 'Exit reader mode');
    closeBtn.style.cssText = 'position:fixed;top:16px;right:16px;z-index:2147483648;cursor:pointer;' +
      'border:1px solid ' + (light ? '#d1d5db' : '#3f4148') + ';background:' + (light ? '#fff' : '#22242a') + ';color:' + (light ? '#374151' : '#d1d5db') + ';' +
      'border-radius:6px;padding:6px 14px;font:600 13px/1 "Segoe UI",system-ui,sans-serif;';
    closeBtn.addEventListener('click', function () {
      dismissReader();
    });

    var body = document.createElement('div');
    body.style.cssText = 'max-width:720px;margin:0 auto;padding:24px 24px 96px;';
    if (art) {
      var clone = sanitizeClone(art);
      body.appendChild(clone);
    } else {
      body.textContent = 'No article content could be extracted from this page.';
    }

    readerOverlay.appendChild(head);
    readerOverlay.appendChild(body);
    document.body ? document.body.appendChild(readerOverlay) : document.documentElement.appendChild(readerOverlay);
    document.body.appendChild(closeBtn);
    readerOverlay._close = closeBtn;
    readerOverlay.focus();
  }

  try {
    Object.defineProperty(window, '__raveAutofill', {
      value: function (payload) { autofill.receive(payload); },
      writable: false,
      configurable: false,
      enumerable: false
    });
  } catch (_) {}
})();
