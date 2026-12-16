// The single-workspace project tree (SPEC §4.2). Keep keyboard travel in
// session order even when only recent and active sessions are shown.
import { loadBriefs, matchesSession } from './mission.js';
import { stepSession } from './route.js';
import { el, sessionMeta, sessionTitle } from './view.js';

const RECENT = 3;
const COLLAPSED = 'bonsai.sidebar.collapsed';

/** Waiting requests take precedence over running work; queued/idle work stays in All. */
export function matchesSessionScope(summary, scope = 'all') {
  if (scope === 'needs') return summary.pending_interactions > 0;
  if (scope === 'running') return !!summary.working && !(summary.pending_interactions > 0);
  return true;
}

export class SessionSidebar {
  constructor({ project, sessions, filter, sessionScopes, scopesEnabled = true }, open, scopeChanged = () => {}) {
    this.project = project;
    this.list = sessions;
    this.filter = filter;
    this.open = open;
    this.rows = new Map();
    this.ids = [];
    this.query = '';
    this.scope = 'all';
    this.scopeChanged = scopeChanged;
    this.scopeButtons = [...(sessionScopes?.querySelectorAll('[data-scope]') ?? [])];
    if (sessionScopes) sessionScopes.hidden = !scopesEnabled;
    for (const button of this.scopeButtons) button.addEventListener('click', () => this.setScope(button.dataset.scope));
    this.older = false;
    try { this.collapsed = localStorage.getItem(COLLAPSED) === '1'; }
    catch { this.collapsed = false; }
    project.addEventListener('click', () => {
      if (this.query || this.scope !== 'all') this.foldSearch = !this.foldSearch;
      else {
        this.collapsed = !this.collapsed;
        try { localStorage.setItem(COLLAPSED, this.collapsed ? '1' : '0'); }
        catch { /* Still usable for this window. */ }
      }
      this.draw();
    });
    // Save scroll before the desktop bridge replaces matching peer rows.
    filter.addEventListener('input', () => this.search(), true);
    filter.addEventListener('keydown', e => this.navigate(e));
    sessions.addEventListener('keydown', e => this.navigate(e));
  }

  search() {
    const tree = this.project.closest?.('.project-list');
    if (!this.query) this.scroll = tree?.scrollTop;
    this.query = this.filter.value.trim().toLowerCase();
    this.foldSearch = false;
    this.draw();
    if (tree) requestAnimationFrame(() => { tree.scrollTop = this.query ? 0 : this.scroll ?? 0; });
  }

  setScope(scope) {
    this.scope = ['needs', 'running'].includes(scope) ? scope : 'all';
    this.foldSearch = false;
    for (const button of this.scopeButtons) button.setAttribute('aria-pressed', String(button.dataset.scope === this.scope));
    this.draw();
    this.scopeChanged(this.scope);
  }

  navigate(e) {
    if (e.isComposing || e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const input = e.target === this.filter;
    if (e.key === 'Escape') {
      if (this.filter.value) {
        e.preventDefault();
        this.filter.value = '';
        this.filter.focus();
        this.search();
      } else if (!input && !this.list.closest('dialog[open]')) {
        e.preventDefault();
        this.filter.focus();
      }
      return;
    }
    if (input && this.list.hidden && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) this.project.click();
    if (this.list.hidden) return;
    if (input && e.key === 'Enter' && (this.query || this.scope !== 'all') && this.ids.length) {
      e.preventDefault();
      if (!e.repeat) this.open(this.ids[0]);
      return;
    }
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    if (!input && !e.target.dataset.id) return;
    e.preventDefault();
    const current = input ? null : Number(e.target.dataset.id);
    if (current === this.ids[0] && e.key === 'ArrowUp') this.filter.focus();
    else this.step(current, e.key === 'ArrowDown' ? 1 : -1, true);
  }

  step(current, delta, browse = false) {
    const id = stepSession(this.ids, current, delta);
    if (id == null || id === current) return;
    if (!this.rows.has(id)) {
      this.older = true;
      this.draw();
    }
    const row = this.rows.get(id);
    if (!this.list.hidden) {
      if (browse) row.focus({ preventScroll: true });
      row.scrollIntoView({ block: 'nearest' });
    }
    if (!browse) this.open(id);
  }

  render(sessions, queue, workspace, current, live, now = Date.now(), drafts = new Set()) {
    // Streaming tokens don't affect the list. Only compare small, live fields.
    const key = JSON.stringify([workspace?.name, workspace?.path, current, live?.running,
      live?.goal, live?.pending.map(p => p.kind), Math.floor(now / 60000), ...drafts]);
    if (key === this.key && sessions === this.sessions && queue === this.queue) return;
    Object.assign(this, { key, sessions, queue, workspace, current, live, now, drafts });
    this.draw();
  }

  draw(toggledOlder = false) {
    if (!this.sessions) return;
    const { query, project, list, workspace, current } = this;
    const name = workspace?.name || 'This workspace';
    const queued = new Map(this.queue.map(entry => [entry.id, entry]));
    const briefs = query ? loadBriefs() : {};
    const scoped = this.sessions.filter(s => matchesSessionScope(s.id === current && this.live
      ? { working: this.live.running, pending_interactions: this.live.pending.length } : s, this.scope));
    const matching = !query || (!query.startsWith('#') && name.toLowerCase().includes(query))
      ? scoped : scoped.filter(s =>
        (this.drafts.has(s.id) && 'draft'.startsWith(query)) ||
        matchesSession(s, queued.get(s.id)?.text ?? s.goal_objective ?? briefs[s.id], query));
    this.ids = matching.map(s => s.id);
    const focused = document.activeElement;
    const focusId = !toggledOlder && list.contains(focused) && focused.dataset.id ? Number(focused.dataset.id) : null;
    const onMore = this.more && focused === this.more;
    list.hidden = query || this.scope !== 'all' ? this.foldSearch : this.collapsed;
    project.title = workspace?.path || name;
    project.setAttribute('aria-expanded', String(!list.hidden));
    project.replaceChildren(el('span', '', name));
    if (query || this.scope !== 'all') project.append(el('span', 'meta', String(matching.length)));
    this.rows.clear();
    const nodes = [];
    let hidden = 0, firstOlder;
    for (const [index, s] of matching.entries()) {
      const active = s.id === current;
      const entry = queued.get(s.id);
      const draft = this.drafts.has(s.id);
      if (!query && index >= RECENT && !active && !draft && s.id !== focusId && !s.working && !s.pending_interactions && !entry) {
        hidden++;
        if (!this.older) continue;
        firstOlder ??= s.id;
      }
      const meta = sessionMeta(s, active ? this.live : null, this.now);
      const title = sessionTitle(s);
      const button = el('button', 'session');
      button.setAttribute('aria-current', String(active));
      button.dataset.id = String(s.id);
      button.title = `${title} · session ${s.id}`;
      const status = entry && !meta.dot ? (entry.state === 'held' ? 'held' : 'queued') : meta.text;
      const showStatus = !draft || entry || meta.dot || s.goal_state || (active && this.live?.goal);
      const field = el('span', `meta-field ${meta.tone}`, showStatus ? status : '');
      if (draft) field.append(el('span', 'draft', 'Draft'));
      button.append(el('span', `dot ${meta.dot}`), el('span', 'title', title), field);
      button.addEventListener('click', () => this.open(s.id));
      this.rows.set(s.id, button);
      const li = el('li');
      li.append(button);
      nodes.push(li);
    }
    this.more = null;
    if (hidden) {
      const li = el('li');
      const more = el('button', 'show-older', this.older ? 'Hide older' : `Show ${hidden} older`);
      more.setAttribute('aria-expanded', String(this.older));
      more.addEventListener('click', () => {
        this.older = !this.older;
        this.draw(true);
      });
      this.more = more;
      li.append(more);
      nodes.push(li);
    }
    if (!nodes.length) {
      const empty = el('li', 'meta empty-list', query ? 'No matching sessions.' : this.scope === 'needs'
        ? 'No sessions need you.' : this.scope === 'running' ? 'Nothing running.' : 'No sessions yet.');
      empty.setAttribute('aria-live', 'polite');
      nodes.push(empty);
    }
    list.replaceChildren(...nodes);
    if (toggledOlder) (this.rows.get(firstOlder) ?? this.more ?? project).focus();
    else if (onMore) (this.more ?? project).focus({preventScroll:true});
    else if (focusId != null) (this.rows.get(focusId) ?? this.more ?? project).focus();
  }
}
