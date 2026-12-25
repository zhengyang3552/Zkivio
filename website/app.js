/* ==========================================================================
   Kivio Flagship Website — Kinetic Signal Field Canvas & Interactive Stages
   ========================================================================== */
(function () {
  'use strict';

  var root = document.documentElement;
  var reducedMotion = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  function getLang() {
    return root.dataset.lang === 'en' ? 'en' : 'zh';
  }

  /* ---------- 1. Hero 60fps Interactive Kinetic Streamline Canvas ---------- */
  function initHeroCanvas() {
    var canvas = document.getElementById('heroCanvas');
    if (!canvas) return;
    var ctx = canvas.getContext('2d');
    if (!ctx) return;

    var palette = getComputedStyle(canvas);
    var ink = palette.getPropertyValue('--text').trim();
    var signal = palette.getPropertyValue('--signal').trim();
    var w = 0;
    var h = 0;
    var dpr = Math.min(window.devicePixelRatio || 1, 2);
    var mouse = { x: 0.72, y: 0.48, tx: 0.72, ty: 0.48, active: false };
    var ribbonCount = 44;

    function resize() {
      var rect = canvas.parentElement.getBoundingClientRect();
      w = Math.max(320, Math.floor(rect.width));
      h = Math.max(480, Math.floor(rect.height));
      canvas.width = Math.floor(w * dpr);
      canvas.height = Math.floor(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    }

    window.addEventListener('pointermove', function (ev) {
      var rect = canvas.getBoundingClientRect();
      if (rect.height <= 0) return;
      mouse.tx = Math.max(0, Math.min(1, (ev.clientX - rect.left) / rect.width));
      mouse.ty = Math.max(0, Math.min(1, (ev.clientY - rect.top) / rect.height));
      mouse.active = true;
    }, { passive: true });

    // Pre-seeded kinetic spark packets gliding along signature vermilion ribbons
    var sparks = [];
    for (var s = 0; s < 14; s++) {
      sparks.push({
        ribbon: (s * 3 + 5) % ribbonCount,
        t: (s * 0.17) % 1,
        speed: 0.0016 + (s % 4) * 0.00055,
        hot: s % 2 === 0
      });
    }

    function ribbonPoint(i, u, time) {
      // Normalized ribbon index -1..1
      var norm = (i / (ribbonCount - 1)) * 2 - 1;
      var x = (u * 1.16 - 0.08) * w;

      // Dual-wave Kivio harmonic convergence anchored on the right side (x ~ 0.72)
      var pinchCenter = mouse.x;
      var dx = u - pinchCenter;
      var pinchEnvelope = Math.exp(-dx * dx * 6.4);
      var spread = h * (0.48 - 0.34 * pinchEnvelope);

      var waveA = Math.sin(u * 5.2 - time * 0.85 + norm * 1.8) * (34 + 28 * (1 - pinchEnvelope));
      var waveB = Math.cos(u * 3.1 + time * 0.55 - norm * 2.4) * 18;
      var yBase = h * (0.50 + (mouse.y - 0.5) * 0.24 * pinchEnvelope);
      var y = yBase + norm * spread + waveA * (0.45 + 0.55 * Math.abs(norm)) + waveB;
      return { x: x, y: y, pinch: pinchEnvelope };
    }

    var startTime = performance.now();

    function drawFrame(now) {
      var time = reducedMotion ? 1.8 : (now - startTime) * 0.001;
      mouse.x += (mouse.tx - mouse.x) * 0.045;
      mouse.y += (mouse.ty - mouse.y) * 0.045;

      ctx.clearRect(0, 0, w, h);

      // Subtle architectural vertical coordinate lines on right stage
      ctx.strokeStyle = ink;
      ctx.globalAlpha = 0.05;
      ctx.lineWidth = 1;
      for (var gx = Math.floor(w * 0.45); gx < w; gx += 120) {
        ctx.beginPath();
        ctx.moveTo(gx, 0);
        ctx.lineTo(gx, h);
        ctx.stroke();
      }

      // Draw kinetic ribbon field
      var steps = 42;
      for (var i = 0; i < ribbonCount; i++) {
        var norm = (i / (ribbonCount - 1)) * 2 - 1;
        var isCore = Math.abs(norm) < 0.22;
        var isSignal = i === 18 || i === 22 || i === 26;

        ctx.beginPath();
        for (var k = 0; k <= steps; k++) {
          var u = k / steps;
          var pt = ribbonPoint(i, u, time);
          if (k === 0) ctx.moveTo(pt.x, pt.y);
          else ctx.lineTo(pt.x, pt.y);
        }

        ctx.strokeStyle = isSignal ? signal : ink;
        ctx.globalAlpha = isSignal ? 0.80 : isCore ? 0.26 : 0.12;
        ctx.lineWidth = isSignal ? 1.65 : isCore ? 1.1 : 0.85;
        ctx.stroke();
      }

      // Sculptural convergence reticle at focal hub
      var hubX = mouse.x * w;
      var hubY = h * (0.50 + (mouse.y - 0.5) * 0.24);
      var grad = ctx.createRadialGradient(hubX, hubY, 4, hubX, hubY, 175);
      ctx.globalAlpha = 1;
      grad.addColorStop(0, 'rgba(255, 77, 28, 0.16)');
      grad.addColorStop(0.45, 'rgba(255, 77, 28, 0.045)');
      grad.addColorStop(1, 'rgba(255, 77, 28, 0)');
      ctx.fillStyle = grad;
      ctx.beginPath();
      ctx.arc(hubX, hubY, 175, 0, Math.PI * 2);
      ctx.fill();

      // Draw crisp glowing sparks traveling along ribbons
      for (var j = 0; j < sparks.length; j++) {
        var sp = sparks[j];
        if (!reducedMotion) {
          sp.t = (sp.t + sp.speed) % 1;
        }
        var p = ribbonPoint(sp.ribbon, sp.t, time);
        ctx.beginPath();
        ctx.arc(p.x, p.y, sp.hot ? 2.6 : 1.9, 0, Math.PI * 2);
        ctx.fillStyle = sp.hot ? signal : ink;
        ctx.fill();
      }

      if (!reducedMotion) {
        requestAnimationFrame(drawFrame);
      }
    }

    resize();
    drawFrame(startTime);
    window.addEventListener('resize', function () {
      resize();
      if (reducedMotion) drawFrame(startTime);
    }, { passive: true });
  }

  /* ---------- 2. Sculpture 01: Interactive Multi-Agent Dispatch Graph ---------- */
  var AGENTS = [
    {
      name: 'Codex CLI',
      audit: 'Antigravity RO',
      path: 'M 142 66 C 245 66, 265 180, 360 180',
      zh: '<strong>Codex CLI</strong> → 隔离 Worktree 改码 → <strong>Antigravity</strong> 只读并发复核',
      en: '<strong>Codex CLI</strong> → isolated worktree → <strong>Antigravity</strong> read-only audit'
    },
    {
      name: 'Claude Code',
      audit: 'Codex Audit',
      path: 'M 142 142 C 245 142, 265 180, 360 180',
      zh: '<strong>Claude Code</strong> → 隔离 Worktree 重构 → <strong>Codex CLI</strong> 独立安全审计',
      en: '<strong>Claude Code</strong> → isolated worktree → <strong>Codex CLI</strong> security audit'
    },
    {
      name: 'Antigravity',
      audit: 'Claude Review',
      path: 'M 142 218 C 245 218, 265 180, 360 180',
      zh: '<strong>Antigravity</strong> → 并行方案推演 → <strong>Claude Code</strong> 架构一致性核验',
      en: '<strong>Antigravity</strong> → parallel design pass → <strong>Claude Code</strong> architecture review'
    },
    {
      name: 'Kivio Rust',
      audit: '32 Sub-Agents',
      path: 'M 142 294 C 245 294, 265 180, 360 180',
      zh: '<strong>Kivio Rust 内核</strong> → 进程内 32 路子智能体扇出 → 3.25 ms 极速收敛',
      en: '<strong>Kivio Rust Core</strong> → 32 in-process sub-agents → 3.25 ms convergence'
    }
  ];

  var activeAgent = 0;

  function renderAgentDispatch(idx) {
    activeAgent = idx;
    var cfg = AGENTS[idx] || AGENTS[0];
    var lang = getLang();

    document.querySelectorAll('.agent-chip').forEach(function (btn) {
      btn.setAttribute('aria-selected', Number(btn.getAttribute('data-agent')) === idx ? 'true' : 'false');
    });

    document.querySelectorAll('.dispatch-svg [data-agent]').forEach(function (node) {
      node.toggleAttribute('data-active', Number(node.getAttribute('data-agent')) === idx);
    });

    var activePath = document.getElementById('activeInTrack');
    if (activePath) activePath.setAttribute('d', cfg.path);

    var motion = document.getElementById('inMotion');
    if (motion) motion.setAttribute('path', cfg.path);

    var auditLbl = document.getElementById('auditNodeLabel');
    if (auditLbl) auditLbl.textContent = cfg.audit;

    var statusEl = document.getElementById('dispatchStatus');
    if (statusEl) statusEl.innerHTML = cfg[lang];
  }

  document.querySelectorAll('[data-agent]').forEach(function (el) {
    el.addEventListener('click', function () {
      renderAgentDispatch(Number(el.getAttribute('data-agent')));
    });
  });

  /* ---------- 3. Act III: Multi-Device Spatial Continuity Morph ---------- */
  var CONTINUITY_MODES = {
    relay: {
      metric: { zh: 'RFC 9449 ES256 DPoP · 零云端明文', en: 'RFC 9449 ES256 DPoP · 0 PLAINTEXT' },
      midOpacity: '1',
      archedOpacity: '1',
      directOpacity: '0',
      motionPath: 'M 272 110 C 350 110, 366 66, 444 66 L 676 66 C 754 66, 770 110, 848 110',
      leftSub: 'kivio up · ShellStream',
      midKicker: 'OFFICIAL RELAY',
      midTitle: 'Kivio Link',
      rightTitle: 'Laptop / Mobile',
      rightSub: 'Hardware ES256 DPoP',
      cards: {
        zh: [
          ['01 / HOST LIFECYCLE', '宿主机独立推进任务', '合上异地设备或锁屏离开，原机器上的构建与推理一秒不停，重连后增量追平所有输出。'],
          ['02 / ZERO-TRUST RELAY', '官方加密引路，零明文落盘', '中继仅核验 Ed25519 宿主身份并透传字节流，不存储你的对话正文，也不持有你的设备私钥。'],
          ['03 / INSTANT TAKEOVER', '两端登录，即刻接管现场', '在两台设备的客户端登录同一账号自动配对，无需任何网页后台或路由器端口映射。']
        ],
        en: [
          ['01 / HOST LIFECYCLE', 'Runs live on the host', 'Lock your phone or close a remote laptop—your workstation keeps building and catches up every missed event.'],
          ['02 / ZERO-TRUST RELAY', 'Encrypted broker, zero plaintext', 'The official relay verifies Ed25519 host identity and forwards multiplexed frames without storing chats or keys.'],
          ['03 / INSTANT TAKEOVER', 'Sign in on both devices', 'Log in with Google or GitHub inside Kivio on both machines—zero web dashboard or VPN required.']
        ]
      }
    },
    lan: {
      metric: { zh: '~2 ms 局域网直连 · 绕过云端', en: '~2 ms DIRECT LAN · ZERO CLOUD HOP' },
      midOpacity: '0.22',
      archedOpacity: '0.16',
      directOpacity: '1',
      motionPath: 'M 272 134 L 848 134',
      leftSub: 'kivio up --lan · Direct',
      midKicker: 'BYPASSED',
      midTitle: 'No Cloud Hop',
      rightTitle: 'Same Wi-Fi Client',
      rightSub: 'Auto-upgraded ~2ms',
      cards: {
        zh: [
          ['01 / SILENT PROBE', '后台静默探测内网直达', '回到同一 Wi-Fi 后客户端自动探测宿主局域网地址，全程无需手动切换连接。'],
          ['02 / ZERO-DROP SWITCH', '不断流无感热切', '正在流式输出的回复与终端会话一字不丢，大体积 Git Diff 直接跑满本地千兆带宽。'],
          ['03 / AUTO FALLBACK', '走出局域网自动回退', '合上电脑出门切回蜂窝网络时，瞬间无感切回加密隧道继续续接。']
        ],
        en: [
          ['01 / SILENT PROBE', 'Background LAN discovery', 'Step onto the same Wi-Fi and Kivio quietly probes your host over local addresses.'],
          ['02 / ZERO-DROP SWITCH', 'Seamless live promotion', 'Active token streams and PTY sessions switch to ~2 ms direct LAN without dropping a single character.'],
          ['03 / AUTO FALLBACK', 'Resilient failover', 'Leave the office and Kivio seamlessly falls back to the encrypted relay with zero interruption.']
        ]
      }
    },
    handoff: {
      metric: { zh: 'HandoffGit · 携带脏代码热迁移', en: 'HandoffGit · LIVE DIRTY-WORKTREE MOVE' },
      midOpacity: '1',
      archedOpacity: '0.35',
      directOpacity: '1',
      motionPath: 'M 272 134 L 848 134',
      leftSub: 'Read-only locked source',
      midKicker: 'PEER LINK · 30D',
      midTitle: 'HandoffGit Bundle',
      rightTitle: 'Home Workstation',
      rightSub: 'Fresh isolated worktree',
      cards: {
        zh: [
          ['01 / FULL WORKTREE', '连同未提交脏代码一起搬走', '打包未推送提交、暂存区与未追踪修改，连同完整对话上下文一键迁移至目标电脑。'],
          ['02 / PATH SAFETY', '严格拦截越界与逃逸', '迁移解包自动阻断 ../ 路径穿越、符号链接逃逸与超大二进制意外同步。'],
          ['03 / LOCAL COMPILE', '换机立即本地全速编译', '目标电脑落入全新隔离 Git Worktree 立刻接手，源端自动只读归档避免双写冲突。']
        ],
        en: [
          ['01 / FULL WORKTREE', 'Move uncommitted dirty edits', 'Packs unpushed commits, staged index, and dirty files alongside the full conversation thread.'],
          ['02 / PATH SAFETY', 'Hardened bundle restore', 'Blocks ../ path traversal, symlink escapes, and accidental oversized binary transfers.'],
          ['03 / LOCAL COMPILE', 'Compile locally on arrival', 'Lands inside a fresh isolated Git worktree on your destination machine while locking the source read-only.']
        ]
      }
    }
  };

  var activeMode = 'relay';

  function renderContinuity(mode) {
    if (!CONTINUITY_MODES[mode]) return;
    activeMode = mode;
    var cfg = CONTINUITY_MODES[mode];
    var lang = getLang();

    document.querySelectorAll('[data-mode]').forEach(function (btn) {
      btn.setAttribute('aria-selected', btn.getAttribute('data-mode') === mode ? 'true' : 'false');
    });

    var metricEl = document.getElementById('continuityMetric');
    if (metricEl) metricEl.textContent = cfg.metric[lang];

    var center = document.getElementById('svgCenterNode');
    var arched = document.getElementById('pathArched');
    var direct = document.getElementById('pathDirect');
    var motion = document.getElementById('spatialMotion');
    if (center) center.style.opacity = cfg.midOpacity;
    if (arched) arched.setAttribute('opacity', cfg.archedOpacity);
    if (direct) direct.setAttribute('opacity', cfg.directOpacity);
    if (motion) motion.setAttribute('path', cfg.motionPath);

    var setText = function (id, val) {
      var el = document.getElementById(id);
      if (el) el.textContent = val;
    };
    setText('svgLeftSub', cfg.leftSub);
    setText('svgMidKicker', cfg.midKicker);
    setText('svgMidTitle', cfg.midTitle);
    setText('svgRightTitle', cfg.rightTitle);
    setText('svgRightSub', cfg.rightSub);

    var list = cfg.cards[lang];
    for (var i = 0; i < 3; i++) {
      setText('spK' + (i + 1), list[i][0]);
      setText('spT' + (i + 1), list[i][1]);
      setText('spD' + (i + 1), list[i][2]);
    }
  }

  document.querySelectorAll('[data-mode]').forEach(function (btn) {
    btn.addEventListener('click', function () {
      renderContinuity(btn.getAttribute('data-mode'));
    });
  });

  /* ---------- 4. Language Toggle & OS Download Label ---------- */
  function updatePrimaryDownloadLabel() {
    var btn = document.getElementById('primaryDownloadBtn');
    if (!btn) return;
    var os = root.dataset.os || 'mac';
    var zhEl = document.getElementById('primaryDownloadLabel');
    var enEl = document.getElementById('primaryDownloadLabelEn');
    if (zhEl) zhEl.textContent = btn.getAttribute('data-zh-' + os) || btn.getAttribute('data-zh-mac');
    if (enEl) enEl.textContent = btn.getAttribute('data-en-' + os) || btn.getAttribute('data-en-mac');
  }

  function applyLang(lang) {
    var next = lang === 'en' ? 'en' : 'zh';
    root.dataset.lang = next;
    root.lang = next === 'zh' ? 'zh-CN' : 'en';
    try { localStorage.setItem('kivio-lang', next); } catch (_) {}
    document.title = next === 'zh'
      ? 'Kivio — 所有智能体，同台共振'
      : 'Kivio — Every agent, one native pulse';
    updatePrimaryDownloadLabel();
    renderAgentDispatch(activeAgent);
    renderContinuity(activeMode);
  }

  var langBtn = document.getElementById('langToggle');
  if (langBtn) {
    langBtn.addEventListener('click', function () {
      applyLang(getLang() === 'zh' ? 'en' : 'zh');
    });
  }

  /* ---------- 5. Scroll Reveal & Topbar Depth ---------- */
  var topbar = document.getElementById('topbar');
  window.addEventListener('scroll', function () {
    if (topbar) topbar.classList.toggle('is-scrolled', window.scrollY > 24);
  }, { passive: true });

  var revealEls = document.querySelectorAll('.reveal');
  if (!reducedMotion && 'IntersectionObserver' in window) {
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          entry.target.classList.add('is-in');
          io.unobserve(entry.target);
        }
      });
    }, { threshold: 0.12, rootMargin: '0px 0px -40px 0px' });
    revealEls.forEach(function (el) { io.observe(el); });
  } else {
    revealEls.forEach(function (el) { el.classList.add('is-in'); });
  }

  /* ---------- 6. Clipboard Copy & QQ Modal ---------- */
  document.querySelectorAll('[data-copy]').forEach(function (el) {
    el.addEventListener('click', function () {
      var text = el.getAttribute('data-copy');
      if (!text || !navigator.clipboard) return;
      navigator.clipboard.writeText(text).then(function () {
        if (el.id === 'cliCopyBtn') {
          var prev = el.textContent;
          el.textContent = getLang() === 'zh' ? '✓ 已复制命令' : '✓ Copied command';
          setTimeout(function () { el.textContent = prev; }, 1500);
        } else {
          var zh = el.querySelector('[data-zh]');
          var en = el.querySelector('[data-en]');
          var pZh = zh ? zh.textContent : '';
          var pEn = en ? en.textContent : '';
          if (zh) zh.textContent = '已复制';
          if (en) en.textContent = 'Copied';
          setTimeout(function () {
            if (zh) zh.textContent = pZh;
            if (en) en.textContent = pEn;
          }, 1500);
        }
      }).catch(function () {});
    });
  });

  var qqModal = document.getElementById('qqModal');
  var openQq = document.getElementById('openQqModal');
  var closeQq = document.getElementById('closeQqModal');
  if (openQq && qqModal) openQq.addEventListener('click', function () { qqModal.classList.add('is-open'); });
  if (closeQq && qqModal) closeQq.addEventListener('click', function () { qqModal.classList.remove('is-open'); });
  if (qqModal) {
    qqModal.addEventListener('click', function (ev) {
      if (ev.target === qqModal) qqModal.classList.remove('is-open');
    });
  }
  document.addEventListener('keydown', function (ev) {
    if (ev.key === 'Escape' && qqModal && qqModal.classList.contains('is-open')) {
      qqModal.classList.remove('is-open');
    }
  });

  /* ---------- 7. Resolve Latest GitHub Release Assets ---------- */
  fetch('https://api.github.com/repos/kivio-app/kivio/releases/latest', {
    headers: { Accept: 'application/vnd.github+json' }
  })
    .then(function (r) { return r.ok ? r.json() : null; })
    .then(function (rel) {
      if (!rel || !Array.isArray(rel.assets)) return;
      var dmg = null;
      var exe = null;
      rel.assets.forEach(function (a) {
        var n = (a.name || '').toLowerCase();
        if (!dmg && n.slice(-4) === '.dmg') dmg = a.browser_download_url;
        if (!exe && (n.slice(-4) === '.exe' || n.slice(-4) === '.msi')) exe = a.browser_download_url;
      });
      var macBtn = document.getElementById('cardMacDownload');
      var winBtn = document.getElementById('cardWinDownload');
      var primary = document.getElementById('primaryDownloadBtn');
      if (macBtn && dmg) macBtn.href = dmg;
      if (winBtn && exe) winBtn.href = exe;
      if (primary) {
        var os = root.dataset.os || 'mac';
        if (os === 'mac' && dmg) primary.href = dmg;
        else if (os === 'win' && exe) primary.href = exe;
        else if (rel.html_url) primary.href = rel.html_url;
      }
    })
    .catch(function () {});

  /* ---------- Boot ---------- */
  initHeroCanvas();
  updatePrimaryDownloadLabel();
  renderAgentDispatch(0);
  renderContinuity('relay');
  if (getLang() === 'en') {
    document.title = 'Kivio — Every agent, one native pulse';
  }
})();
