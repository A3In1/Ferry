// The page's movement: sections fade in as they scroll into view, the header firms up once the page
// scrolls, the menu opens on small screens, and a little ferry carries a file from the phone to the laptop.
// Everything is decoration: without this script the page is complete, and with "reduce motion" set it stays still.
(function () {
  'use strict';
  const still = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const root = document.documentElement;
  root.classList.add('js');

  function ready(fn) {
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', fn);
    else fn();
  }

  ready(() => {
    // fade in on scroll
    const items = document.querySelectorAll('.reveal');
    if (still || !('IntersectionObserver' in window)) {
      items.forEach((el) => el.classList.add('in'));
    } else {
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

    // header: solid once scrolled
    const top = document.getElementById('top');
    const onScroll = () => top && top.classList.toggle('scrolled', window.scrollY > 8);
    window.addEventListener('scroll', onScroll, { passive: true });
    onScroll();

    // menu on small screens
    const toggle = document.getElementById('menuToggle');
    const nav = document.getElementById('nav');
    if (toggle && nav) {
      const set = (open) => {
        root.classList.add('menu-used');
        toggle.setAttribute('aria-expanded', String(open));
        root.classList.toggle('menu-open', open);
      };
      toggle.addEventListener('click', () => set(toggle.getAttribute('aria-expanded') !== 'true'));
      nav.addEventListener('click', (e) => { if (e.target.closest('a')) set(false); });
      document.addEventListener('keydown', (e) => { if (e.key === 'Escape') set(false); });
    }

    sail(document.querySelector('.scene-svg'));
  });

  /** The ferry: follows the dashed route, pauses at each end, and the file lands on the laptop. */
  function sail(svg) {
    if (!svg) return;
    const route = svg.querySelector('.route');
    const boat = svg.querySelector('.boat');
    const landed = svg.querySelector('.landed');
    if (!route || !boat || typeof route.getTotalLength !== 'function') return;
    const length = route.getTotalLength();
    const place = (t) => {
      const p = route.getPointAtLength(t * length);
      const q = route.getPointAtLength(Math.min(length, t * length + 1));
      const angle = (Math.atan2(q.y - p.y, q.x - p.x) * 180) / Math.PI;
      // keep the boat upright-ish: lean with the water, not flip over
      const lean = Math.max(-28, Math.min(28, angle));
      boat.setAttribute('transform', `translate(${p.x.toFixed(1)} ${p.y.toFixed(1)}) rotate(${lean.toFixed(1)})`);
    };
    if (still) {
      place(1);
      if (landed) landed.classList.add('on');
      return;
    }
    const CROSS = 2600; // ms on the water
    const WAIT = 1400; // ms docked at each end
    const cycle = CROSS + WAIT * 2;
    const ease = (x) => (x < 0.5 ? 2 * x * x : 1 - Math.pow(-2 * x + 2, 2) / 2);
    let start = null;
    let visible = true;
    if ('IntersectionObserver' in window) {
      new IntersectionObserver(([e]) => { visible = e.isIntersecting; }).observe(svg);
    }
    const frame = (now) => {
      if (start === null) start = now;
      if (visible && !document.hidden) {
        const t = (now - start) % cycle;
        if (t < WAIT) {
          place(0);
          if (landed) landed.classList.remove('on');
          boat.classList.remove('gone');
        } else if (t < WAIT + CROSS) {
          place(ease((t - WAIT) / CROSS));
        } else {
          place(1);
          boat.classList.add('gone');
          if (landed) landed.classList.add('on');
        }
      }
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }
})();
