// Runs before first paint: applies the Light/Dark choice saved by the theme
// button (a display preference only; never queries or answers). "Auto" means
// no attribute, and the CSS follows the operating system.
'use strict';
try {
  const t = localStorage.getItem('gumshoe.theme');
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
} catch { /* storage unavailable: stay on Auto */ }

// Hide the wordmark's strokes until app.js decides whether to write them by
// hand (ui.handwriting). Failsafe: show them anyway after 3 s.
document.documentElement.classList.add('intro-pending');
setTimeout(() => document.documentElement.classList.remove('intro-pending'), 3000);
