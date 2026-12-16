// The desktop shell supplies navigation metadata only. Every session opens
// in its own webview, so no peer can send messages or answer an approval here.
window.__BONSAI_DESKTOP__.projects = (home, matchesScope = () => true, newAgent, manageHistory, renamed = () => {}, palette) => {
  const native = window.__BONSAI_DESKTOP__;
  Object.assign(native, {home, newAgent, manageHistory});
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
  // Older CLI builds don't expose the workspace palette.
  const picker = palette
    ? button('button', '', () => palette.open(commands(), 'Switch project'))
    : node('select', '');
  const label = node('div', 'mode');
  if (palette) {
    picker.setAttribute('aria-haspopup', 'dialog');
    Object.assign(picker.style, {display:'block', overflow:'hidden', textOverflow:'ellipsis', whiteSpace:'nowrap'});
  }
  picker.setAttribute('aria-label', 'Switch project');
  picker.style.maxWidth = 'min(19vw, 200px)';
  label.append(picker);
  document.querySelector('.brand').after(label);
  shell.classList.add('desktop');
  panel.setAttribute('aria-label', 'Projects and agents');
  filter.placeholder = 'Search…';
  filter.setAttribute('aria-label', 'Search projects and chats');
  const tree = node('div', '');
  const status = node('div', 'meta');
  status.setAttribute('role', 'status');
  const add = button('icon-button', '+', () => act({type: 'pick'}));
  add.title = 'Add folder';
  add.setAttribute('aria-label', add.title);
  panel.querySelector('.project-heading').append(add);
  panel.querySelector('.sidebar-head').after(status);
  localGroup.parentElement.append(tree);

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

  function commands() {
    const items = projects.filter(p => !p.current && !p.loading).map(p => ({
      id: 'project-' + p.label, group: 'Project', label: p.name,
      detail: p.saved ? 'Saved' : 'Open', keywords: 'switch folder ' + (p.saved ? 'saved' : 'open'),
      run: () => switchTo(p, shell.classList.contains('home') ? 'board' : 'resume'),
    }));
    items.push({id:'pick', group:'Project', label:'Add folder…', run:() => act({type:'pick'})});
    if (projects.some(p => !p.current && !p.loading && !p.saved)) {
      items.push({id:'close', group:'Project', label:'Close this project…', detail:current.name, run:() => act({type:'close'})});
    }
    return items;
  }

  function updatePicker() {
    picker.title = 'Switch project · ' + current.name;
    if (palette) {
      picker.textContent = current.name + '  ▾';
      picker.setAttribute('aria-label', picker.title);
      return;
    }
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
  }

  function row(p, agent) {
    const item = node('li', '');
    const entry = button('session', '', () => switchTo(p, { chat: agent.id }));
    const title = agent.title?.trim() || 'Session ' + agent.id;
    const state = p.saved || p.loading ? '' : agent.pending_interactions ? 'Needs you' : agent.working ? 'Running' : agent.queued ? 'Queued' : '';
    entry.dataset.key = p.label + ':' + agent.id;
    entry.title = title + ' · ' + p.name + ' · #' + agent.id + (p.saved ? ' · Saved history' : '');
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
      const pending = !p.saved && !p.loading && agents.filter(a => a.pending_interactions).length;
      const badge = node('span', 'meta inbox-count', pending + ' waiting');
      const header = button('project-name', '', () => {
        if (!query) (scope === 'all' ? expanded : scopedExpanded).set(p.label, list.hidden);
        list.hidden = !list.hidden;
        syncFold();
      });
      function syncFold() {
        header.setAttribute('aria-expanded', String(!list.hidden));
        badge.hidden = !list.hidden;
      }
      header.title = p.name + ' · ' + (p.loading ? 'Opening…' : p.saved ? 'Saved' : 'Open') + ' · ' + agents.length;
      header.setAttribute('aria-description', header.title);
      header.dataset.key = p.label;
      header.append(node('span', '', p.name));
      if (p.loading) header.append(node('span', 'meta', 'Opening…'));
      else if (query || scope !== 'all') header.append(node('span', 'meta', String(agents.length)));
      list.hidden = !query && !(scope === 'all'
        ? expanded.get(p.label) ?? !p.saved
        : scopedExpanded.get(p.label) ?? true);
      if (pending && !query && scope === 'all') header.append(badge);
      syncFold();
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
        if (!query && index >= 3 && !agent.working && !agent.queued && !agent.pending_interactions) {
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
      const actions = node('div', 'project-row');
      actions.append(header);
      for (const [action, icon, title] of [['history', '⋯', 'Manage history'], ['new', '+', 'New agent']]) {
        const control = button('icon-button', icon, () => switchTo(p, action));
        control.dataset.key = p.label + ':' + action;
        control.disabled = p.loading || (action === 'history' && !p.agents?.length);
        control.title = title + ' · ' + p.name;
        control.setAttribute('aria-label', control.title);
        actions.append(control);
      }
      group.append(actions, list);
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
      if (changed) { updatePicker(); renamed(); }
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
    if (e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      const header = e.target.closest('.project')?.querySelector('.project-name');
      if (!header) return;
      e.preventDefault();
      if (e.target !== header) {
        if (e.key === 'ArrowLeft') header.focus();
      } else if ((e.key === 'ArrowRight') !== (header.getAttribute('aria-expanded') === 'true')) {
        header.click();
      } else if (e.key === 'ArrowRight') {
        header.closest('.project').querySelector('.session')?.focus();
      }
      return;
    }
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
    commands,
    get name() { return current?.name; },
    cleared() {
      if (projects.some(p => !p.current && !p.loading && !p.saved)) act({type:'cleared'});
    },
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
        if (location.pathname === '/' && native.resume !== 0 && !sessions.length) {
          history.replaceState(null, '', '/new');
        }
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
