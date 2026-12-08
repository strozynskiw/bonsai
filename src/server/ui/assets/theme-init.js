// Run before the stylesheet, without inline script or a relaxed CSP.
(() => {
  let preference = 'system';
  try { preference = localStorage.getItem('bonsai.theme'); } catch { /* use the system */ }
  const dark = preference === 'dark' || (preference !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
})();
