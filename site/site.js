// The page's movement, all decoration: without this script the page is complete, and with "reduce motion"
// set it stays still.
// - The sea: a canvas behind the whole page. Lines of water ripple around the pointer and wherever you
//   click; as you scroll down the waves drift up and away, light rays and drifting specks take over, and
//   the water gets deeper, so no section sits on a plain background.
// - The ferry: a boat carries a file from the phone to the laptop; a tap on the scene sends another.
// - Cargo: feature cards and other blocks drop in and land as their group scrolls into view.
// - The header firms up once the page scrolls, and the menu opens on small screens.
(function () {
  'use strict';
  const still = !!(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
  const root = document.documentElement;
  root.classList.add('js');

  function ready(fn) {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fn);
    else fn();
  }

  ready(() => {
    const sea = Sea(document.getElementById('sea'));
    reveal();
    cargo();
    header();
    menu();
    sail(document.querySelector('.scene-svg'), document.getElementById('scene'), sea);
  });

  /** Headings and lines fade up as they come into view. */
  function reveal() {
    const items = document.querySelectorAll('.reveal');
    if (still || !('IntersectionObserver' in window)) {
      items.forEach((el) => el.classList.add('in'));
      return;
    }
    const io = new IntersectionObserver((entries) => {
      for (const e of entries) {
        if (e.isIntersecting) {
          e.target.classList.add('in');
          io.unobserve(e.target);
        }
      }
    }, { rootMargin: '0px 0px -8% 0px', threshold: 0.12 });
    items.forEach((el) => io.observe(el));
  }

  /** Blocks marked .drop fall in like cargo, one after another, when their group comes into view. */
  function cargo() {
    const groups = new Map();
    document.querySelectorAll('.drop').forEach((el) => {
      const g = el.parentElement;
      if (!groups.has(g)) groups.set(g, []);
      groups.get(g).push(el);
    });
    if (still || !('IntersectionObserver' in window)) {
      groups.forEach((els) => els.forEach((el) => el.classList.add('landed')));
      return;
    }
    root.classList.add('drops');
    let seed = 7;
    const rnd = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
    groups.forEach((els) => els.forEach((el, i) => {
      // each block tumbles a little differently on the way down
      el.style.setProperty('--tilt', `${(rnd() * 14 - 7).toFixed(1)}deg`);
      el.style.setProperty('--delay', `${i * 110}ms`);
    }));
    const io = new IntersectionObserver((entries) => {
      for (const e of entries) {
        if (!e.isIntersecting) continue;
        io.unobserve(e.target);
        const els = groups.get(e.target) || [];
        els.forEach((el) => el.classList.add('landed'));
        // the deck under the feature cards gives a small bump as the last card lands
        const deck = e.target.parentElement && e.target.parentElement.querySelector('.deck');
        if (deck) setTimeout(() => deck.classList.add('thud'), 600 + els.length * 110);
      }
    }, { rootMargin: '0px 0px -10% 0px', threshold: 0.1 });
    groups.forEach((_, g) => io.observe(g));
  }

  function header() {
    const top = document.getElementById('top');
    const onScroll = () => top && top.classList.toggle('scrolled', window.scrollY > 8);
    window.addEventListener('scroll', onScroll, { passive: true });
    onScroll();
  }

  function menu() {
    const toggle = document.getElementById('menuToggle');
    const nav = document.getElementById('nav');
    if (!toggle || !nav) return;
    const set = (open) => {
      root.classList.add('menu-used');
      toggle.setAttribute('aria-expanded', String(open));
      root.classList.toggle('menu-open', open);
    };
    toggle.addEventListener('click', () => set(toggle.getAttribute('aria-expanded') !== 'true'));
    nav.addEventListener('click', (e) => { if (e.target.closest('a')) set(false); });
    document.addEventListener('keydown', (e) => { if (e.key === 'Escape') set(false); });
  }

  /**
   * The sea behind the page. Returns { splash(x, y) } so other parts can start a ripple at a point on screen.
   * Draws into a fixed canvas; pauses while the tab is hidden; draws one still frame under reduced motion.
   */
  function Sea(canvas) {
    const none = { splash() {} };
    if (!canvas || !canvas.getContext) return none;
    const ctx = canvas.getContext('2d');
    if (!ctx) return none;
    root.classList.add('has-sea');

    let w = 0, h = 0, dpr = 1;
    const pointer = { x: 0, y: 0, tx: 0, ty: 0, active: false };
    const ripples = []; // { x, y (page coordinates), born }
    const specks = [];
    let seed = 11;
    const rnd = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);

    function size() {
      dpr = Math.min(window.devicePixelRatio || 1, window.innerWidth < 700 ? 1.25 : 1.6);
      w = window.innerWidth;
      h = window.innerHeight;
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      const want = Math.round(Math.min(110, (w * h) / 16000));
      while (specks.length < want) {
        specks.push({ x: rnd() * w, y: rnd() * h, r: 0.6 + rnd() * 1.8, vy: -(0.08 + rnd() * 0.3),
          vx: 0, phase: rnd() * 6.28, tw: 0.4 + rnd() * 0.6 });
      }
      specks.length = want;
    }

    const mix = (a, b, k) => a + (b - a) * k;
    const rgb = (c, a) => `rgba(${c[0] | 0},${c[1] | 0},${c[2] | 0},${a})`;
    const lerpC = (a, b, k) => [mix(a[0], b[0], k), mix(a[1], b[1], k), mix(a[2], b[2], k)];
    const SURF_TOP = [6, 21, 40], SURF_BOT = [10, 52, 78], DEEP_TOP = [4, 10, 24], DEEP_BOT = [8, 26, 54];

    function glowAt(x, y, r, c, a) {
      if (a <= 0) return;
      const rg = ctx.createRadialGradient(x, y, 0, x, y, r);
      rg.addColorStop(0, rgb(c, a));
      rg.addColorStop(1, rgb(c, 0));
      ctx.fillStyle = rg;
      ctx.fillRect(x - r, y - r, r * 2, r * 2);
    }

    function frame(now) {
      const t = now / 1000;
      const sy = window.scrollY;
      const depth = Math.min(1, sy / (h * 2.2));

      // the water: lighter near the surface, darker as you go down
      const g = ctx.createLinearGradient(0, 0, 0, h);
      g.addColorStop(0, rgb(lerpC(SURF_TOP, DEEP_TOP, depth), 1));
      g.addColorStop(1, rgb(lerpC(SURF_BOT, DEEP_BOT, depth), 1));
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, w, h);

      // soft glows that drift with the depth
      const big = Math.max(w, h);
      glowAt(w * 0.82, h * (0.7 - depth * 0.3), big * 0.45, [26, 166, 183], 0.2 - depth * 0.06);
      glowAt(w * 0.15, h * (0.2 + depth * 0.5), big * 0.4, [47, 107, 255], 0.14 + depth * 0.08);

      // light rays from the surface, stronger once you are below the waves
      const rays = w < 700 ? 4 : 6;
      for (let i = 0; i < rays; i++) {
        const x = (w * (i + 0.5)) / rays + Math.sin(t * 0.25 + i * 1.7) * 60;
        const spread = 90 + 40 * Math.sin(t * 0.3 + i);
        const a = (0.025 + 0.055 * depth) * (0.6 + 0.4 * Math.sin(t * 0.5 + i * 2.1));
        const rg = ctx.createLinearGradient(0, 0, 0, h);
        rg.addColorStop(0, `rgba(165,243,252,${a.toFixed(3)})`);
        rg.addColorStop(1, 'rgba(165,243,252,0)');
        ctx.fillStyle = rg;
        ctx.beginPath();
        ctx.moveTo(x - 30, 0);
        ctx.lineTo(x + 30, 0);
        ctx.lineTo(x + spread + 140, h);
        ctx.lineTo(x - spread + 140, h);
        ctx.closePath();
        ctx.fill();
      }

      // the water follows the pointer smoothly
      pointer.x += (pointer.tx - pointer.x) * 0.12;
      pointer.y += (pointer.ty - pointer.y) * 0.12;

      // waves: a band of lines that starts in the hero and drifts up and away as you scroll, then a
      // second, fainter band far below so the deeper sections still have moving water
      for (let i = ripples.length - 1; i >= 0; i--) if (now - ripples[i].born > 3200) ripples.splice(i, 1);
      const small = w < 700;
      waves(t, now, sy, h * 0.5 - sy * 0.55, small ? 22 : 34, small ? 12 : 14, 1);
      // the deeper band keeps coming round as you scroll, so every section has some moving water
      const deepIn = Math.max(0, Math.min(1, (sy - h * 0.4) / (h * 0.6)));
      if (deepIn > 0) {
        const loop = (sy * 0.35) % (h * 1.6);
        waves(t, now, sy, h * 1.25 - loop, small ? 14 : 20, small ? 16 : 20, 0.6 * deepIn);
      }

      // specks drifting up through the water; the pointer pushes them aside
      const speckA = 0.18 + 0.5 * Math.min(1, depth * 1.6);
      for (const s of specks) {
        if (pointer.active) {
          const dx = s.x - pointer.x, dy = s.y - pointer.y;
          const d2 = dx * dx + dy * dy;
          if (d2 < 140 * 140 && d2 > 1) {
            const d = Math.sqrt(d2);
            const f = (1 - d / 140) * 0.9;
            s.vx += (dx / d) * f;
            s.y += (dy / d) * f;
          }
        }
        s.vx *= 0.92;
        s.x += s.vx + Math.sin(t * 0.6 + s.phase) * 0.15;
        s.y += s.vy;
        if (s.y < -10) { s.y = h + 10; s.x = rnd() * w; }
        if (s.x < -10) s.x = w + 10;
        if (s.x > w + 10) s.x = -10;
        const a = speckA * (0.5 + 0.5 * Math.sin(t * s.tw * 3 + s.phase));
        ctx.fillStyle = `rgba(204,251,241,${a.toFixed(3)})`;
        ctx.beginPath();
        ctx.arc(s.x, s.y, s.r, 0, 6.283);
        ctx.fill();
      }

      // a soft light under the pointer
      if (pointer.active) glowAt(pointer.x, pointer.y, 180, [94, 234, 212], 0.09);
    }

    function waves(t, now, sy, band, lines, gap, strength) {
      const step = w < 700 ? 14 : 10;
      for (let i = 0; i < lines; i++) {
        const y0 = band + i * gap;
        if (y0 < -60 || y0 > h + 60) continue;
        ctx.beginPath();
        let near = 0;
        for (let x = -10; x <= w + 10; x += step) {
          let y = y0 + 9 * Math.sin(x / 90 + i * 0.6 + t * 0.7) + 5 * Math.sin(x / 37 + i - t * 1.1);
          if (pointer.active) {
            const d = Math.hypot(x - pointer.x, y0 - pointer.y);
            if (d < 260) {
              const k = Math.exp(-((d / 150) ** 2));
              y -= 24 * k * Math.sin(d / 16 - t * 4);
              near = Math.max(near, k);
            }
          }
          for (const r of ripples) {
            const age = (now - r.born) / 1000;
            const d = Math.hypot(x - r.x, y0 - (r.y - sy));
            const k = Math.exp(-(((d - age * 260) / 26) ** 2)) * Math.max(0, 1 - age / 3.2);
            y -= 18 * k;
            near = Math.max(near, k * 0.8);
          }
          if (x === -10) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        const fade = Math.max(0, Math.min(1, (y0 + 40) / 120)); // lines thin out at the top edge
        const a = (0.1 + 0.08 * Math.sin(i * 0.9 + t)) * strength + 0.55 * near;
        ctx.strokeStyle = `rgba(94,234,212,${(a * fade).toFixed(3)})`;
        ctx.lineWidth = near > 0.5 ? 2 : 1.1;
        ctx.stroke();
      }
    }

    size();
    let sizeTimer = 0;
    window.addEventListener('resize', () => {
      clearTimeout(sizeTimer);
      sizeTimer = setTimeout(() => { size(); if (still) frame(0); }, 120);
    });

    if (still) {
      frame(0);
      window.addEventListener('scroll', () => frame(0), { passive: true });
      return none;
    }

    const move = (e) => {
      pointer.tx = e.clientX;
      pointer.ty = e.clientY;
      if (!pointer.active) { pointer.x = pointer.tx; pointer.y = pointer.ty; pointer.active = true; }
    };
    window.addEventListener('pointermove', move, { passive: true });
    window.addEventListener('pointerdown', (e) => {
      move(e);
      // a click on open water, not on a link, button or card, sends out a ring
      if (!e.target.closest('a, button, input, label, .card, .scene')) splash(e.clientX, e.clientY);
    }, { passive: true });
    document.documentElement.addEventListener('pointerleave', () => { pointer.active = false; });

    function splash(x, y) {
      ripples.push({ x, y: y + window.scrollY, born: performance.now() });
      if (ripples.length > 6) ripples.shift();
      for (let i = 0; i < 8; i++) {
        specks.push({ x: x + (rnd() - 0.5) * 30, y, r: 1 + rnd() * 2.4, vy: -(0.6 + rnd() * 1.2),
          vx: (rnd() - 0.5) * 2, phase: rnd() * 6.28, tw: 1 });
      }
      while (specks.length > 160) specks.shift();
    }

    let running = !document.hidden;
    document.addEventListener('visibilitychange', () => {
      const was = running;
      running = !document.hidden;
      if (running && !was) requestAnimationFrame(loop);
    });
    function loop(now) {
      if (!running) return;
      frame(now);
      requestAnimationFrame(loop);
    }
    if (running) requestAnimationFrame(loop);
    return { splash };
  }

  /** The ferry: follows the dashed route, waits at each end, and the file lands on the laptop. */
  function sail(svg, scene, sea) {
    if (!svg) return;
    const route = svg.querySelector('.route');
    const boat = svg.querySelector('.boat');
    const landed = svg.querySelector('.landed');
    if (!route || !boat || typeof route.getTotalLength !== 'function') return;
    const length = route.getTotalLength();
    const place = (k) => {
      const p = route.getPointAtLength(k * length);
      const q = route.getPointAtLength(Math.min(length, k * length + 1));
      const angle = (Math.atan2(q.y - p.y, q.x - p.x) * 180) / Math.PI;
      const lean = Math.max(-28, Math.min(28, angle)); // lean with the water, never capsize
      boat.setAttribute('transform', `translate(${p.x.toFixed(1)} ${p.y.toFixed(1)}) rotate(${lean.toFixed(1)})`);
    };
    if (still) {
      place(1);
      if (landed) landed.classList.add('on');
      return;
    }
    const CROSS = 2600, WAIT = 1400, cycle = CROSS + WAIT * 2;
    const ease = (x) => (x < 0.5 ? 2 * x * x : 1 - Math.pow(-2 * x + 2, 2) / 2);
    let start = null, visible = true, splashed = true;
    if ('IntersectionObserver' in window) {
      new IntersectionObserver(([e]) => { visible = e.isIntersecting; }).observe(svg);
    }
    // a tap on the scene sends the next file straight away, with a ring where you tapped
    if (scene) {
      scene.classList.add('tappable');
      scene.addEventListener('click', (e) => {
        start = performance.now() - WAIT;
        sea.splash(e.clientX, e.clientY);
      });
    }
    const frame = (now) => {
      if (start === null) start = now;
      if (visible && !document.hidden) {
        const k = (now - start) % cycle;
        if (k < WAIT) {
          place(0);
          splashed = false;
          if (landed) landed.classList.remove('on');
          boat.classList.remove('gone');
        } else if (k < WAIT + CROSS) {
          place(ease((k - WAIT) / CROSS));
        } else {
          place(1);
          boat.classList.add('gone');
          if (landed) landed.classList.add('on');
          if (!splashed) { // the file lands: a small ring at the laptop
            splashed = true;
            const r = boat.getBoundingClientRect();
            if (r.width) sea.splash(r.left + r.width / 2, r.top + r.height / 2);
          }
        }
      }
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }
})();
