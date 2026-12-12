// Run before the stylesheet, without inline script or a relaxed CSP.
(() => {
  let preference = 'system';
  try {
    const size = localStorage.getItem('bonsai.textSize');
    if (size === 'large' || size === 'larger') document.documentElement.dataset.textSize = size;
  } catch { /* use the browser's default size */ }
  try { preference = localStorage.getItem('bonsai.theme'); } catch { /* use the system */ }
  const dark = preference === 'dark' || (preference !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
})();
