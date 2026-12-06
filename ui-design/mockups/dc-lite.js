// Minimal renderer for the subset of the .dc.html format used by the bonsai
// mockups: {{path}} holes, <sc-for>, <sc-if>, <helmet>, renderVals().
(function () {
  class DCLogic {
    constructor(props) { this.props = props || {}; this.state = {}; }
    setState(s) { Object.assign(this.state, s); }
  }
  const HOLE = /\{\{\s*([^}]+?)\s*\}\}/g;
  function lookup(path, scope) {
    if (path === 'true') return true;
    if (path === 'false') return false;
    if (/^-?\d+(\.\d+)?$/.test(path)) return Number(path);
    return path.split('.').reduce((v, k) => (v == null ? undefined : v[k]), scope);
  }
  function interp(text, scope) {
    return text.replace(HOLE, (_, p) => { const v = lookup(p, scope); return v == null ? '' : String(v); });
  }
  function wholeHole(text) { const m = /^\{\{\s*([^}]+?)\s*\}\}$/.exec(text.trim()); return m && m[1]; }
  function renderChildren(src, dst, scope) {
    for (const n of Array.from(src.childNodes)) renderNode(n, dst, scope);
  }
  function renderNode(n, dst, scope) {
    if (n.nodeType === Node.TEXT_NODE) { dst.appendChild(document.createTextNode(interp(n.nodeValue, scope))); return; }
    if (n.nodeType !== Node.ELEMENT_NODE) return;
    const tag = n.localName;
    if (tag === 'sc-for') {
      const list = lookup(wholeHole(n.getAttribute('list')), scope) || [];
      const as = n.getAttribute('as') || 'item';
      list.forEach((item, i) => {
        const s = Object.create(scope); s[as] = item; s.$index = i;
        renderChildren(n, dst, s);
      });
      return;
    }
    if (tag === 'sc-if') {
      if (lookup(wholeHole(n.getAttribute('value')), scope)) renderChildren(n, dst, scope);
      return;
    }
    const el = n.cloneNode(false);
    for (const a of Array.from(n.attributes)) {
      if (a.name.startsWith('hint-')) { el.removeAttribute(a.name); continue; }
      if (!a.value.includes('{{')) continue;
      const w = wholeHole(a.value);
      const v = w ? lookup(w, scope) : null;
      if (w && typeof v === 'function') el.removeAttribute(a.name);
      else el.setAttribute(a.name, interp(a.value, scope));
    }
    renderChildren(n, el, scope);
    dst.appendChild(el);
  }
  function run() {
    const host = document.querySelector('x-dc');
    const helmet = host.querySelector('helmet');
    if (helmet) { Array.from(helmet.childNodes).forEach((c) => document.head.appendChild(c)); helmet.remove(); }
    const script = document.querySelector('script[data-dc-script]');
    const Component = new Function('DCLogic', script.textContent + '\nreturn Component;')(DCLogic);
    const vals = new Component({}).renderVals();
    const frag = document.createDocumentFragment();
    renderChildren(host, frag, vals);
    host.replaceWith(frag);
    document.querySelectorAll('script').forEach((s) => s.remove());
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', run); else run();
})();
