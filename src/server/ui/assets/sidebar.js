// Project focus keeps local keyboard travel in session order. The desktop
// bridge resolves cross-project navigation in the owning window.
import { loadBriefs, matchesSession } from './mission.js';
import { wireOptions } from './dom.js';
import { stepSession } from './route.js';
import { el, sessionMeta, sessionTitle, activityText, runClock } from './view.js';

const RECENT = 3;

/** Exclude cold snapshots. Live prompts override a stale local status. */
export function activityRows(local, peers, queued, current, live, includeRecent = true) {
  const groups = new Map(['Needs you', 'Running', 'Queued', 'Recent'].map(label => [label, []]));
  function add(session, peer) {
    const active = !peer && session.id === current && live;
    const pending = active ? live.pending.length : session.pending_interactions;
    const running = active ? live.running : session.working;
    const waiting = peer ? session.queued : queued.has(session.id);
    const group = pending ? 'Needs you' : running ? 'Running' : waiting ? 'Queued' : 'Recent';
    if (includeRecent || group !== 'Recent') groups.get(group).push({session, peer});
  }
  for (const session of local) add(session);
  for (const peer of peers) {
    if (!peer.current && !peer.loading && !peer.saved) {
      for (const session of peer.agents ?? []) add(session, peer);
    }
  }
  const recent = groups.get('Recent');
  recent.sort((a,b) => (b.session.updated_at_ms ?? 0) - (a.session.updated_at_ms ?? 0));
  recent.splice(RECENT);
  return groups;
}
const COLLAPSED = 'bonsai.sidebar.collapsed';

/** Waiting requests take precedence over running work; queued/idle work stays in All. */
export function matchesSessionScope(summary, scope = 'all') {
  if (scope === 'needs') return summary.pending_interactions > 0;
  if (scope === 'running') return !!summary.working && !(summary.pending_interactions > 0);
  return true;
}

export class SessionSidebar {
  constructor(dom, open, scopeChanged = () => {}) {
    const { project, sessions, filter, sessionScopes, projects, scopesEnabled = true, searchChats } = dom;
    this.projects = projects;
    this.dom = dom;
    this.mode = '';
    this.project = project;
    this.list = sessions;
    this.filter = filter;
    this.open = open;
    this.rows = new Map();
    this.ids = [];
    this.query = '';
    this.found = new Map();
    this.searchChats = searchChats;
    this.scope = 'all';
    this.scopeChanged = scopeChanged;
    this.scopesEnabled = scopesEnabled;
    if (sessionScopes) sessionScopes.hidden = !this.scopesEnabled;
    this.scopeButtons = [...(sessionScopes?.querySelectorAll('[data-scope]') ?? [])];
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
    const navigate = e => this.navigate(e);
    filter.addEventListener('keydown', navigate);
    sessions.addEventListener('keydown', navigate);
    if (!dom.sessionPanel) return;
    this.views = {projects:dom.projectSwitch, search:dom.searchOpen, activity:dom.activityOpen};
    if (!projects?.mode) dom.projectSwitch.before(project);
    for (const [view, control] of Object.entries(this.views)) {
      control.onclick = () => this.show(view === this.mode ? '' : view);
    }
    wireOptions(dom.sidebarMore, dom.sidebarOptions);
    dom.sidebarBack.onclick = () => this.show();
    dom.sidebarBack.onkeydown = dom.activityList.onkeydown = navigate;
    dom.sessionPanel.addEventListener('keydown', e => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
      if (this.mode) {
        this.show();
        e.preventDefault();
      }
    });
  }

  show(view = '') {
    const d = this.dom, old = this.views[this.mode];
    const scroll = d.sessions.closest('.project-list');
    if (!this.mode) this.savedScroll = scroll.scrollTop;
    this.mode = view;
    this.foldSearch = false;
    this.filter.value = this.query = '';
    this.lookup();
    this.filter.placeholder = view === 'projects' ? 'Find a project' : 'Search chats';
    d.sideTools.hidden = !!view;
    d.sidebarBack.hidden = !view;
    this.filter.setAttribute('aria-label', this.filter.placeholder);
    this.filter.setAttribute('aria-controls', view === 'projects' ? 'project-choices' : 'sessions');
    d.sideSearch.hidden = !view || view === 'activity';
    d.sessionScopes.hidden = !this.scopesEnabled || view !== 'search';
    d.activityList.hidden = view !== 'activity';
    d.sessions.parentElement.hidden = view === 'projects' || view === 'activity';
    for (const [name, control] of Object.entries(this.views)) control.setAttribute('aria-expanded', String(view === name));
    this.projects?.mode?.(view);
    if (this.scope !== 'all') this.setScope('all');
    else this.draw();
    scroll.scrollTop = view ? 0 : this.savedScroll ?? 0;
    (view ? this.entry() : old)?.focus({preventScroll:true});
  }

  entry() {
    return this.mode === 'activity' ? this.dom.sidebarBack : this.mode ? this.filter : this.dom.searchOpen;
  }

  search() {
    if (this.mode === 'projects') return;
    const tree = this.list.closest?.('.project-list');
    if (!this.query) this.scroll = tree?.scrollTop;
    this.query = this.filter.value.trim().toLowerCase();
    this.foldSearch = false;
    this.lookup();
    this.draw();
    if (tree) requestAnimationFrame(() => { tree.scrollTop = this.query ? 0 : this.scroll ?? 0; });
  }

  /** Messages are searched on the server, a moment after the last key. */
  lookup() {
    clearTimeout(this.timer);
    this.request?.abort();
    this.found = new Map();
    const { query } = this;
    this.looking = !!this.searchChats && query.length > 1 && !query.startsWith('#');
    this.lookupFailed = false;
    if (!this.looking) return;
    this.timer = setTimeout(async () => {
      const request = this.request = new AbortController();
      let matches = [], failed = false;
      try { ({ matches } = await this.searchChats(query, request.signal)); }
      catch { failed = true; }
      if (request !== this.request || request.signal.aborted || query !== this.query) return;
      this.found = new Map(matches.map(match => [match.session_id, match]));
      this.looking = false;
      this.lookupFailed = failed;
      this.draw();
    }, 200);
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
    const delta = e.key === 'ArrowDown' ? 1 : e.key === 'ArrowUp' ? -1 : 0;
    if (this.mode === 'activity') {
      if (!delta) return;
      e.preventDefault();
      const rows = [this.dom.sidebarBack, ...this.dom.activityList.querySelectorAll('button')];
      rows[rows.indexOf(e.target) + delta]?.focus();
      return;
    }
    if (this.mode === 'projects' || e.target === this.dom.sidebarBack) return;
    const input = e.target === this.filter;
    if (e.key === 'Escape') {
      if (this.filter.value) {
        e.preventDefault();
        this.filter.value = '';
        this.filter.focus();
        this.search();
      } else if (!input && !this.dom.sideSearch?.hidden && !this.list.closest('dialog[open]')) {
        e.preventDefault();
        this.filter.focus();
      }
      return;
    }
    if (input && this.list.hidden && delta) this.project.click();
    if (this.list.hidden) return;
    if (input && e.key === 'Enter' && (this.query || this.scope !== 'all') && this.ids.length) {
      e.preventDefault();
      if (!e.repeat) this.open(this.ids[0], this.found.get(this.ids[0]));
      return;
    }
    if (!delta || (!input && !e.target.dataset.id)) return;
    e.preventDefault();
    const current = input ? null : Number(e.target.dataset.id);
    if (current === this.ids[0] && delta < 0) (this.dom.sideSearch?.hidden ? this.dom.activityOpen : this.filter).focus();
    else this.step(current, delta, true);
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
      live?.goal, this.mode === 'activity' && live?.status, live?.pending.map(p => p.kind), Math.floor(now / 60000), ...drafts]);
    const peers = this.projects?.peers;
    if (key === this.key && sessions === this.sessions && queue === this.queue && this.peers === peers) return;
    this.peers = peers;
    Object.assign(this, { key, sessions, queue, workspace, current, live, now, drafts });
    this.draw();
  }

  activity(name, queued) {
    const { activityList, activityCount, projects } = this.dom;
    if (!activityList) return;
    const groups = activityRows(this.sessions, this.peers ?? [], queued, this.current, this.live, !activityList.hidden);
    const waiting = groups.get('Needs you').length;
    const running = groups.get('Running').length;
    activityCount.textContent = waiting ? waiting + ' waiting' : running ? running + ' running' : '';
    activityCount.classList.toggle('attention', !!waiting);
    if (activityList.hidden) return;
    const focused = activityList.contains(document.activeElement) && document.activeElement.dataset.chat;
    const nodes = [];
    for (const [label, entries] of groups) {
      if (entries.length) nodes.push(el('li', 'side-label', label));
      for (const {session, peer} of entries) {
        const li = el('li');
        const row = el('button', 'session');
        row.dataset.chat = (peer?.label ?? '') + ':' + session.id;
        row.title = sessionTitle(session);
        row.setAttribute('aria-current', String(!peer && session.id === this.current));
        const folder = projects?.activityName?.(peer) ?? peer?.name ?? name;
        row.append(el('span', 'title', row.title), el('span', 'meta', '#' + session.id + ' · ' + folder));
        if (label === 'Running' || label === 'Needs you') {
          const live = !peer && session.id === this.current && this.live;
          const task = activityText(session, live || null);
          const line = el('span', 'activity-task');
          if (session.run_started_at_ms) line.append(runClock(session.run_started_at_ms));
          line.append(el('span', '', task));
          row.title += ' · ' + task;
          row.append(line);
        } else if (label === 'Queued' && !peer && queued.get(session.id)?.state === 'held') {
          row.append(el('span', 'meta', 'Held · Open Mission Control'));
        } else if (label === 'Recent' && session.completion_status) {
          row.lastChild.textContent += ' · ' + session.completion_status.replaceAll('_', ' ');
        }
        row.onclick = () => {
          this.show();
          if (peer) projects.openChat(peer, session.id);
          else this.open(session.id);
        };
        li.append(row);
        nodes.push(li);
      }
    }
    activityList.replaceChildren(...(nodes.length ? nodes : [el('li', 'meta empty-list', 'No activity yet.')]));
    if (focused) ([...activityList.querySelectorAll('button')].find(row => row.dataset.chat === focused) ?? this.dom.sidebarBack).focus({preventScroll:true});
  }

  draw(toggledOlder = false) {
    if (!this.sessions) return;
    const { query, project, list, workspace, current } = this;
    const name = workspace?.name || 'This workspace';
    const queued = new Map(this.queue.map(entry => [entry.id, entry]));
    this.activity(name, queued);
    const filtered = query || this.scope !== 'all';
    if (this.projects?.mode) project.hidden = this.mode !== 'search' || !filtered;
    const briefs = query ? loadBriefs() : {};
    const scoped = this.sessions.filter(s => matchesSessionScope(s.id === current && this.live
      ? { working: this.live.running, pending_interactions: this.live.pending.length } : s, this.scope));
    const matching = !query || (!query.startsWith('#') && name.toLowerCase().includes(query))
      ? scoped : scoped.filter(s =>
        (this.drafts.has(s.id) && 'draft'.startsWith(query)) ||
        this.found.has(s.id) || matchesSession(s, queued.get(s.id)?.text ?? s.goal_objective ?? briefs[s.id], query));
    this.ids = matching.map(s => s.id);
    const focused = document.activeElement;
    const focusId = !toggledOlder && list.contains(focused) && focused.dataset.id ? Number(focused.dataset.id) : null;
    const onMore = this.more && focused === this.more;
    list.hidden = filtered ? this.foldSearch : !project.hidden && this.collapsed;
    project.title = workspace?.path || name;
    project.setAttribute('aria-expanded', String(!list.hidden));
    project.replaceChildren(this.projects?.currentLabel?.() ?? el('span', '', name));
    if (filtered) project.append(el('span', 'meta', String(matching.length)));
    this.rows.clear();
    const nodes = [];
    let hidden = 0, firstOlder, previousDay;
    let earlier = 0;
    const today = new Date(this.now).setHours(0,0,0,0);
    for (const [index, s] of matching.entries()) {
      const active = s.id === current;
      const entry = queued.get(s.id);
      const draft = this.drafts.has(s.id);
      const day = !s.updated_at_ms ? '' : s.updated_at_ms >= today ? 'Today' : 'Earlier';
      const position = day === 'Earlier' ? earlier++ : index;
      if (!query && position >= RECENT && !active && !draft && s.id !== focusId && !s.working && !s.pending_interactions && !entry) {
        hidden++;
        if (!this.older) continue;
        firstOlder ??= s.id;
      }
      if (!filtered && day && day !== previousDay) {
        nodes.push(el('li', 'side-label', day));
        previousDay = day;
      }
      const meta = sessionMeta(s, active ? this.live : null, this.now);
      const title = sessionTitle(s);
      const button = el('button', 'session');
      button.setAttribute('aria-current', String(active));
      button.dataset.id = String(s.id);
      button.title = `${title} · session ${s.id}`;
      const status = entry && !meta.dot ? (entry.state === 'held' ? 'held' : 'queued') : meta.text;
      const showStatus = entry || meta.dot || s.goal_state || (active && this.live?.goal);
      if (status) button.title += ' · ' + status;
      const field = el('span', `meta-field ${meta.tone}`, showStatus ? status : '');
      if (draft) field.append(el('span', 'draft', 'Draft'));
      button.append(el('span', `dot ${meta.dot}`), el('span', 'title', this.mode === 'search' ? '#' + s.id + ' · ' + title : title), field);
      const match = this.found.get(s.id);
      if (match) {
        const line = el('span', 'match-line');
        if (match.match == null) line.append('In a hidden credential');
        else line.append(match.before, el('mark', '', match.match), match.after);
        button.append(line);
      }
      button.addEventListener('click', () => this.open(s.id, match));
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
      const empty = el('li', 'meta empty-list', query ? this.looking ? 'Searching messages…' : this.lookupFailed ? 'No matching titles. Messages could not be searched.' : 'No matching chats.' : this.scope === 'needs'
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
