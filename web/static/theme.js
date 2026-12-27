// Sets the theme before the first paint: the saved choice, or the system's.
// A file of its own, as the content security policy allows no inline script.
(() => {
  let saved = null;
  try {
    saved = localStorage.getItem('theme');
  } catch {
    // Storage may be turned off; the system's choice then applies.
  }
  const dark =
    saved === 'dark' || (saved !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.classList.toggle('dark', dark);
})();
