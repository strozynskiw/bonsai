// The desktop shell supplies navigation metadata only. Every session opens
// in its own webview, so no peer can send messages or answer an approval here.
window.__BONSAI_DESKTOP__.projects = (home, matchesScope = () => true) => {
  const native = window.__BONSAI_DESKTOP__;
  native.home = home;
  const request = event => window.__TAURI_INTERNALS__.invoke('projects', { event });
  const shell = document.querySelector('.shell');
  const panel = document.querySelector('#session-panel');
  const filter = document.querySelector('#filter');
  const localGroup = panel.querySelector('.project');
  const node = (tag, cls, text = '') => {
    const item = document.createElement(tag);
    item.className = cls;
    item.textContent = text;
    return item;
  };
  const button = (cls, text, click) => {
    const item = node('button', cls, text);
    item.type = 'button';
    item.addEventListener('click', click);
    return item;
  };

  let current, revision, published, selected, listing = false, first = true, scope = 'all';
  let projects = [];
  const expanded = new Map(), scopedExpanded = new Map(), older = new Set();
  const picker = node('select', '');
  const label = node('label', 'mode');
  picker.setAttribute('aria-label', 'Switch project');
  picker.style.maxWidth = 'min(19vw, 200px)';
  label.append(picker);
  document.querySelector('.brand').after(label);
  shell.classList.add('desktop');
  panel.setAttribute('aria-label', 'Projects and agents');
  panel.querySelector('.all-sessions').textContent = '← Mission Control';
  filter.placeholder = 'Search projects and agents';
  const tree = node('div', '');
  const status = node('div', 'meta');
  status.setAttribute('role', 'status');
  const add = button('button', '＋ Add folder…', () => act({type: 'pick'}));
  panel.querySelector('.sidebar-head').after(add, status);
  const currentLabel = node('p', 'current-project-label', 'Current project');
  localGroup.before(currentLabel);
  panel.append(tree);

  async function act(event) {
    status.textContent = '';
    try { await request(event); }
    catch {
      status.textContent = 'Could not open project. Try again.';
      revision = undefined;
      refresh();
    }
  }

  function switchTo(project, destination) {
    act({type: 'switch', label: project.label, destination});
  }

  picker.addEventListener('change', () => {
    const choice = picker.value;
    picker.value = current.label;
    if (choice === 'pick' || choice === 'close') act({type: choice});
    else switchTo({label: choice}, shell.classList.contains('home') ? 'board' : 'resume');
  });

  function updatePicker() {
    const open = node('optgroup', ''), saved = node('optgroup', '');
    open.label = 'Open projects';
    saved.label = 'Saved projects';
    for (const p of projects) {
      const option = new Option(p.name, p.label);
      option.disabled = p.loading;
      (p.saved ? saved : open).append(option);
    }
    picker.replaceChildren(open, ...(saved.children.length ? [saved] : []), new Option('＋ Add folder…', 'pick'));
    if (projects.some(p => !p.current && !p.loading && !p.saved)) {
      picker.add(new Option('Close this project…', 'close'));
    }
    picker.value = current.label;
    picker.title = 'Switch project · ' + current.name;
  }

  function row(p, agent) {
    const item = node('li', '');
    const entry = button('session', '', () => switchTo(p, { chat: agent.id }));
    const title = agent.title?.trim() || 'Session ' + agent.id;
    const state = p.saved || p.loading ? '' : agent.pending_interactions ? 'Needs you' : agent.working ? 'Running' : agent.queued ? 'Queued' : '';
    entry.dataset.key = p.label + ':' + agent.id;
    entry.title = title + ' · ' + p.name + ' · #' + agent.id + (p.saved ? ' · Saved history' : '');
    entry.setAttribute('aria-label', [title, state].filter(Boolean).join(' · '));
    if (state) entry.append(node('span', agent.working && !agent.pending_interactions ? 'dot running' : 'dot attention'));
    entry.append(node('span', 'title', title));
    if (state) entry.append(node('span', 'meta-field' + (agent.pending_interactions ? ' attention' : ''), state));
    item.append(entry);
    return item;
  }

  function hideEmptyLocalGroup() {
    // The existing sidebar reports local misses. Only show that message
    // when the entire search is empty, including saved projects.
    localGroup.hidden = (!!filter.value.trim() || scope !== 'all') && !!tree.children.length &&
      !!localGroup.querySelector('.empty-list');
    currentLabel.hidden = localGroup.hidden;
  }

  function draw() {
    const query = filter.value.trim().toLowerCase();
    const focused = document.activeElement?.dataset?.key;
    const groups = [];
    for (const p of projects) {
      if (p.current) continue;
      const all = (p.agents ?? []).filter(a => (scope === 'all' || (!p.saved && !p.loading)) && matchesScope(a, scope));
      const matches = !query || p.name.toLowerCase().includes(query);
      const agents = matches ? all : all.filter(a =>
        [a.title || 'Session ' + a.id, a.model, '#' + a.id].some(t => t?.toLowerCase().includes(query)));
      if (!matches && !agents.length) continue;
      if (scope !== 'all' && !agents.length) continue;
      const group = node('div', 'project');
      const list = node('ul', 'session-list');
      const header = button('project-name', '', () => {
        (scope === 'all' ? expanded : scopedExpanded).set(p.label, list.hidden);
        list.hidden = !list.hidden;
        header.setAttribute('aria-expanded', String(!list.hidden));
      });
      header.title = p.name;
      header.dataset.key = p.label;
      header.append(node('span', '', p.name), node('span', 'meta', String(agents.length)),
        node('span', 'project-state', p.loading ? 'Opening…' : p.saved ? 'Saved' : 'Open'));
      list.hidden = !query && !(scope === 'all'
        ? expanded.get(p.label) ?? (!p.saved || groups.length < 2)
        : scopedExpanded.get(p.label) ?? true);
      header.setAttribute('aria-expanded', String(!list.hidden));
      if (!agents.length) {
        const item = node('li', '');
        const open = button('show-older', p.loading ? 'Opening…' : 'Open project', () => switchTo(p, 'resume'));
        open.disabled = p.loading;
        item.append(open);
        list.append(item);
      }
      const showAll = query || older.has(p.label);
      let hidden = 0;
      for (const [index, agent] of agents.entries()) {
        if (!query && index >= 10 && !agent.working && !agent.queued && !agent.pending_interactions) {
          hidden++;
          if (!showAll) continue;
        }
        list.append(row(p, agent));
      }
      if (hidden) {
        const item = node('li', '');
        const more = button('show-older', showAll ? 'Hide older' : 'Show ' + hidden + ' older', () => {
          if (showAll) older.delete(p.label);
          else older.add(p.label);
          draw();
        });
        more.dataset.key = p.label + ':more';
        item.append(more);
        list.append(item);
      }
      group.append(header, list);
      groups.push(group);
    }
    tree.replaceChildren(...groups);
    requestAnimationFrame(hideEmptyLocalGroup);
    if (focused) {
      let restored = false;
      for (const item of tree.querySelectorAll('button')) {
        if (item.dataset.key === focused && !item.closest('[hidden]')) { item.focus({preventScroll:true}); restored = true; break; }
      }
      if (!restored && document.activeElement === document.body) filter.focus({preventScroll:true});
    }
  }

  async function refresh() {
    if (listing) return;
    listing = true;
    try {
      const update = await request({type: 'list', revision});
      if (!update) return;
      const [version, next] = update;
      const names = items => JSON.stringify(items.map(({label, name, loading, saved, current}) => [label, name, loading, saved, current]));
      const changed = names(next) !== names(projects);
      current = next.find(p => p.current);
      projects = next;
      if (changed) updatePicker();
      draw();
      revision = version;
      status.textContent = '';
    } catch { status.textContent = 'Could not refresh projects.'; }
    finally { listing = false; }
  }
  filter.addEventListener('input', draw);
  filter.addEventListener('keydown', e => {
    if (e.key === 'Escape') { requestAnimationFrame(draw); return; }
    if ((!filter.value.trim() && scope === 'all') || e.isComposing || e.repeat || e.altKey || e.ctrlKey || e.metaKey ||
        !localGroup.querySelector('.empty-list')) return;
    const match = [...tree.querySelectorAll('.session')].find(row => !row.closest('[hidden]'));
    if (!match || !['Enter', 'ArrowDown'].includes(e.key)) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (e.key === 'Enter') match.click();
    else match.focus();
  });
  tree.addEventListener('keydown', e => {
    if (!['ArrowDown', 'ArrowUp', 'Escape'].includes(e.key)) return;
    const buttons = [...tree.querySelectorAll('button')].filter(b => !b.disabled && !b.closest('[hidden]'));
    const index = buttons.indexOf(e.target);
    if (index < 0) return;
    e.preventDefault();
    const next = index + (e.key === 'ArrowDown' ? 1 : -1);
    if (next < 0 || e.key === 'Escape') filter.focus();
    else buttons[next]?.focus();
  });
  window.addEventListener('focus', refresh);
  setInterval(() => { if (!document.hidden && document.hasFocus()) refresh(); }, 1500);
  refresh();

  return {
    scope(value) {
      const next = ['needs', 'running'].includes(value) ? value : 'all';
      if (scope !== next) scopedExpanded.clear();
      scope = next;
      draw();
    },
    selected(id) {
      if (id === selected) return;
      selected = id;
      request({type: 'selected', id}).catch(() => { selected = undefined; });
    },
    publish(sessions, queue = []) {
      if (first && sessions) {
        // connect() reads this route after fetching the session list. Never
        // override a deep link or send a missing chat to the wrong server.
        first = false;
        if (location.pathname === '/' && native.resume !== 0 && sessions.length) {
          const recent = sessions.reduce((a, b) => a.updated_at_ms > b.updated_at_ms ? a : b);
          const target = sessions.find(s => s.id === native.resume) ?? recent;
          history.replaceState(null, '', '/s/' + target.id);
        }
      }
      const queued = new Set(queue.map(q => q.id));
      const agents = sessions?.map(s => ({
        id: s.id, title: s.title, model: s.model, working: !!s.working,
        pending_interactions: s.pending_interactions ?? 0, queued: queued.has(s.id),
        updated_at_ms: s.updated_at_ms,
      })).sort((a, b) => b.updated_at_ms - a.updated_at_ms) ?? null;
      const key = JSON.stringify(agents);
      if (published === key) return;
      published = key;
      request({type: 'publish', agents}).catch(() => { published = undefined; });
    },
  };
};
