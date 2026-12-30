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

  // ------------------------------------------------------- F11 full screen hint
  // Shown for 3 seconds after F11 full screen starts. Esc leaves full screen
  // while the hint is armed, then normal page shortcuts apply again.
  var fsState = { armed: false, host: null, timer: 0, fade: 0 };
  function removeFsHost() {
    if (fsState.host && fsState.host.parentNode) fsState.host.parentNode.removeChild(fsState.host);
    fsState.host = null;
  }
  function hideFsHint() {
    if (fsState.timer) { clearTimeout(fsState.timer); fsState.timer = 0; }
    if (fsState.fade) { clearTimeout(fsState.fade); fsState.fade = 0; }
    removeFsHost();
  }
  function showFsHint() {
    hideFsHint();
    var host = document.createElement('div');
    host.id = '__rave_fullscreen_hint';
    host.setAttribute('aria-hidden', 'true');
    host.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:0;height:0;z-index:2147483647;pointer-events:none;';
    var shadow = host.attachShadow({ mode: 'closed' });
    shadow.innerHTML =
      '<style>' +
      '.pill{position:fixed;top:22px;left:50%;transform:translate(-50%,0);display:flex;align-items:center;gap:10px;' +
      'padding:9px 16px 9px 10px;border-radius:999px;background:rgba(20,21,30,.92);color:#f2f3fa;' +
      'font:13px/1.2 "Segoe UI",system-ui,-apple-system,sans-serif;letter-spacing:normal;white-space:nowrap;' +
      'box-shadow:0 10px 30px rgba(0,0,0,.35),0 2px 6px rgba(0,0,0,.25);border:1px solid rgba(255,255,255,.12);' +
      'box-sizing:border-box;opacity:0;transition:opacity .25s ease,transform .25s ease;}' +
      '.pill.in{opacity:1;}' +
      '.pill.out{opacity:0;transform:translate(-50%,-6px);}' +
      '.key{display:inline-flex;align-items:center;justify-content:center;min-width:34px;height:24px;padding:0 8px;' +
      'border-radius:6px;background:rgba(255,255,255,.14);border:1px solid rgba(255,255,255,.22);' +
      'font:600 12px/1 "Segoe UI",system-ui,sans-serif;box-sizing:border-box;}' +
      '</style>' +
      '<div class="pill"><span class="key">Esc</span><span>Press Esc to exit full screen</span></div>';
    (document.documentElement || document.body).appendChild(host);
    fsState.host = host;
    var pill = shadow.querySelector('.pill');
    if (pill) requestAnimationFrame(function () { pill.className = 'pill in'; });
    fsState.timer = setTimeout(function () {
      fsState.timer = 0;
      if (pill) pill.className = 'pill';
      fsState.fade = setTimeout(removeFsHost, 300);
    }, 3000);
  }
  function setFullscreenHint(on) {
    fsState.armed = !!on;
    if (on) showFsHint(); else hideFsHint();
  }

  window.addEventListener('keydown', function (e) {
    if (fsState.armed && e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      fsState.armed = false;
      post({ type: 'shortcut', action: 'exit_fullscreen' });
      return;
    }
    var action = shortcutFor(e);
    if (!action) return;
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
      if (passwordFields().length === 0) return;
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
      if (!sawPasswordOnPage && passwordFields().length > 0) {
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

  try {
    Object.defineProperty(window, '__raveAutofill', {
      value: function (payload) { autofill.receive(payload); },
      writable: false,
      configurable: false,
      enumerable: false
    });
  } catch (_) {}

  try {
    Object.defineProperty(window, '__raveFsHint', {
      value: function (on) { setFullscreenHint(on); },
      writable: false,
      configurable: false,
      enumerable: false
    });
  } catch (_) {}
})();
