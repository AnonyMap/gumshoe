// Runs before first paint: applies the Light/Dark choice saved by the theme
// button (a display preference only; never queries or answers). "Auto" means
// no attribute, and the CSS follows the operating system.
'use strict';
try {
  const t = localStorage.getItem('gumshoe.theme');
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
} catch { /* storage unavailable: stay on Auto */ }
