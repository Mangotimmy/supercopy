// Progressive enhancement: native CSS Scroll-Driven Animations run in supporting browsers.
// IntersectionObserver fallback runs ONLY when scroll-driven animations are unsupported
// AND the user has not requested reduced motion.
(() => {
  const prefersMotion = matchMedia('(prefers-reduced-motion: no-preference)').matches;
  const nativeScrollTimeline =
    typeof CSS !== 'undefined' &&
    typeof CSS.supports === 'function' &&
    CSS.supports('(animation-timeline: view()) and (animation-range: entry)');

  if (!prefersMotion || nativeScrollTimeline || !('IntersectionObserver' in window)) {
    return;
  }

  document.documentElement.classList.add('js-io-fallback');

  // Apply non-blocking stagger indices to grouped cards so grid rows settle smoothly.
  document.querySelectorAll('.feature-grid, .dl-grid').forEach((grid) => {
    grid.querySelectorAll(':scope > .reveal').forEach((card, idx) => {
      card.style.setProperty('--stagger-i', String(idx % 6));
    });
  });

  const observer = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (entry.isIntersecting) {
          entry.target.classList.add('is-visible');
          observer.unobserve(entry.target);
        }
      }
    },
    { threshold: 0.12, rootMargin: '0px 0px -32px 0px' }
  );

  document.querySelectorAll('.reveal').forEach((el) => observer.observe(el));
})();
