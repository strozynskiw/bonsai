// The desktop shell supplies navigation metadata only. Every session opens
// in its own webview, so no peer can send messages or answer an approval here.
window.__BONSAI_DESKTOP__.projects = (home, matchesScope = () => true, newAgent, manageHistory, renamed = () => {}, palette) => {
  const native = window.__BONSAI_DESKTOP__;
  Object.assign(native, {home, newAgent, manageHistory});
  const request = event => window.__TAURI_INTERNALS__.invoke('projects', { event });
  const shell = document.querySelector('.shell');
  const panel = document.querySelector('#session-panel');
  const filter = document.querySelector('#filter');
  const chatHelp = filter.title;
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
  let projects = [], own = [], mode = '';
  const switcher = document.querySelector('#project-switch');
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
  if (switcher) {
    switcher.hidden = false;
    switcher.setAttribute('aria-controls', 'project-choices');
  } else document.querySelector('.brand').after(label);
  shell.classList.add('desktop');
  panel.setAttribute('aria-label', 'Projects and agents');
  filter.placeholder = 'Search…';
  filter.setAttribute('aria-label', 'Search projects and chats');
  const tree = node('div', '');
  tree.id = 'project-choices';
  const status = node('div', 'meta');
  status.setAttribute('role', 'status');
  const add = button('icon-button', '+', () => act({type: 'pick'}));
  add.title = 'Add folder';
  add.setAttribute('aria-label', add.title);
  if (switcher) {
    add.textContent = '+  Add folder';
    add.className = 'all-sessions';
  }
  panel.querySelector('.project-heading').append(add);
  (switcher ? panel.querySelector('.side-head') : panel.querySelector('.sidebar-head')).after(status);
  localGroup.parentElement.append(tree);

  const stale = 'Could not refresh projects.';
  /** Problems take a line of their own; good news is only read aloud. */
  function report(text, problem = true) {
    status.className = problem ? 'meta' : 'visually-hidden';
    status.textContent = text;
  }

  async function act(event) {
    report('', false);
    try {
      await request(event);
      if (event.type === 'pin' || event.type === 'order') await refresh();
    }
    catch {
      report(event.type === 'pin' ? 'Could not save the pin. Try again.'
        : event.type === 'order' ? 'Could not save the order. Try again.' : 'Could not open project. Try again.');
      revision = undefined;
      if (event.type !== 'pin') refresh();
    }
  }

  function switchTo(project, destination) {
    if (switcher && mode) document.querySelector('#sidebar-back').click();
    act({type: 'switch', label: project.label, destination});
  }

  picker.addEventListener('change', () => {
    const choice = picker.value;
    picker.value = current.label;
    if (choice === 'pick' || choice === 'close') act({type: choice});
    else switchTo({label: choice}, shell.classList.contains('home') ? 'board' : 'resume');
  });

  const closeProject = button('all-sessions', 'Close this project…', () => act({type:'close'}));
  if (switcher) {
    closeProject.hidden = true;
    document.querySelector('#sidebar-options').append(closeProject);
  }
  function canClose() {
    return projects.some(p => !p.current && !p.loading && !p.saved);
  }

  function commands(includeAgents = false) {
    const items = projects.filter(p => !p.current && !p.loading).sort(pinnedFirst).map(p => ({
      id: 'project-' + p.label, group: 'Project', label: p.name,
      detail: p.path || (p.saved ? 'Saved' : 'Open'), keywords: 'switch folder ' + (p.saved ? 'saved' : 'open'),
      run: () => switchTo(p, shell.classList.contains('home') ? 'board' : 'resume'),
    }));
    if (includeAgents) for (const project of projects) {
      if (project.current || project.loading) continue;
      for (const agent of project.agents ?? []) {
        items.push({
          id: 'peer-' + project.label + '-' + agent.id, sessionId: agent.id, group: 'Agent',
          label: agent.title?.trim() || 'Session ' + agent.id,
          detail: project.name + ' · #' + agent.id,
          keywords: ['session chat', project.name, agent.model, agent.pending_interactions ? 'waiting' :
            agent.working ? 'running' : agent.completion_status].join(' '),
          run: () => switchTo(project, { chat:agent.id }),
        });
      }
    }
    items.push({id:'pick', group:'Project', label:'Add folder…', run:() => act({type:'pick'})});
    if (canClose()) {
      items.push({id:'close', group:'Project', label:'Close this project…', detail:current.name, run:() => act({type:'close'})});
    }
    return items;
  }

  // The shell appends the shortest distinguishing parent to duplicate
  // folder names. Check the actual basename before splitting: a folder can
  // contain the separator itself. Keep the original name for search and AT.
  function identity(p) {
    const folder = p.path?.split(/[\\/]/).at(-1);
    const prefix = folder + ' · ';
    return folder && p.name.startsWith(prefix)
      ? {folder, parent:p.name.slice(prefix.length)}
      : {folder:p.name};
  }

  function projectLabel(p, showPath = false) {
    const {folder, parent} = identity(p);
    const label = node('span', showPath ? 'title' : '', folder);
    const detail = parent || (showPath && p.path);
    if (detail) label.append(node('span', 'where', detail));
    return label;
  }

  function updatePicker() {
    picker.title = 'Switch project · ' + current.name;
    if (switcher) {
      closeProject.hidden = !canClose();
      switcher.title = picker.title;
      switcher.setAttribute('aria-label', picker.title);
      switcher.replaceChildren(projectLabel(current));
      return;
    }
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
    if (canClose()) {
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
    entry.append(node('span', 'title', mode === 'search' ? '#' + agent.id + ' · ' + title : title));
    if (state) entry.append(node('span', 'meta-field' + (agent.pending_interactions ? ' attention' : ''), state));
    item.append(entry);
    return item;
  }

  function pinnedFirst(a, b) {
    return Number(!!b.pinned) - Number(!!a.pinned);
  }

  /** What a project is doing, in the words of the sidebar. */
  function activity(p) {
    if (p.loading) return ['Opening…', ''];
    const agents = p.saved ? [] : (p.current ? own : p.agents) ?? [];
    const waiting = agents.filter(a => a.pending_interactions).length;
    const running = agents.filter(a => a.working && !a.pending_interactions).length;
    return waiting ? [waiting + ' waiting', ' attention'] : running ? [running + ' running', ' running'] : ['', ''];
  }

  /** Put a pinned project before another one, or last. */
  async function place(p, before) {
    await act({type:'order', label:p.label, before:before?.label ?? null});
    const pins = projects.filter(p => p.pinned);
    if (!status.textContent) report(p.name + ' is ' + (pins.findIndex(x => x.label === p.label) + 1) + ' of ' + pins.length, false);
  }

  // Follow the pointer here: the window takes native drags before a page sees them.
  let dragged;
  function sortable(row, select, p) {
    row.dataset.sortable = p.label;
    select.title += ' · Drag or press Alt+↑ or Alt+↓ to move';
    select.addEventListener('keydown', e => {
      if (!e.altKey || e.repeat || (e.key !== 'ArrowUp' && e.key !== 'ArrowDown')) return;
      e.preventDefault();
      const pins = projects.filter(p => p.pinned);
      const at = pins.findIndex(x => x.label === p.label);
      if (e.key === 'ArrowUp' ? at > 0 : at < pins.length - 1) place(p, pins[at + (e.key === 'ArrowUp' ? -1 : 2)]);
    });
    select.addEventListener('pointerdown', down => {
      if (down.button || down.pointerType === 'touch') return;
      // A held row keeps its place until it is let go.
      dragged = p;
      const others = [...row.parentElement.children].filter(x => x !== row && x.dataset.sortable);
      const ends = new AbortController();
      const listen = (type, handle, capture = true) => window.addEventListener(type, handle, { capture, signal: ends.signal });
      const unmark = () => others.forEach(other => { delete other.dataset.drop; });
      let moving = false, spot;
      const move = e => {
        moving ||= Math.abs(e.clientY - down.clientY) > 4;
        if (!moving) return;
        row.dataset.dragging = '';
        unmark();
        spot = undefined;
        for (const other of others) {
          const { top, bottom } = other.getBoundingClientRect();
          if (e.clientY < top || e.clientY > bottom) continue;
          spot = { label: other.dataset.sortable, after: e.clientY > (top + bottom) / 2 };
          other.dataset.drop = spot.after ? 'after' : 'before';
        }
      };
      const stop = drop => {
        ends.abort();
        unmark();
        delete row.dataset.dragging;
        dragged = undefined;
        if (moving) {
          // Letting go is not a click on the project.
          const swallow = e => { e.preventDefault(); e.stopPropagation(); };
          window.addEventListener('click', swallow, true);
          setTimeout(() => window.removeEventListener('click', swallow, true));
        }
        // Redraw after the click, which still needs its row.
        if (!drop || !spot) return void setTimeout(draw);
        const pins = projects.filter(x => x.pinned && x.label !== p.label);
        place(p, pins[pins.findIndex(x => x.label === spot.label) + (spot.after ? 1 : 0)]);
      };
      listen('pointermove', move);
      listen('pointerup', () => stop(true));
      listen('pointercancel', () => stop(false));
      listen('blur', () => stop(false), false);
      listen('keydown', e => {
        if (e.key !== 'Escape') return;
        e.preventDefault();
        e.stopPropagation();
        stop(false);
      });
    });
  }

  function projectChoices(query) {
    const groups = [];
    let heading;
    for (const p of projects.filter(p => (p.name + ' ' + (p.path ?? '')).toLowerCase().includes(query)).sort(pinnedFirst)) {
      const section = p.pinned ? 'Pinned' : 'Recent';
      if (heading !== section) {
        heading = section;
        groups.push(node('div', 'side-label', section));
      }
      const row = node('div', 'project-row choice');
      const select = button('session', '', () => {
        if (p.current) document.querySelector('#sidebar-back').click();
        else switchTo(p, 'resume');
      });
      const [state, tone] = activity(p);
      select.append(projectLabel(p, true));
      select.title = [p.name, p.path, p.loading ? 'Opening…' : p.saved ? 'Saved' : 'Open'].filter(Boolean).join(' · ');
      select.setAttribute('aria-label', ['Open ' + p.name, state].filter(Boolean).join(', '));
      select.setAttribute('aria-description', select.title);
      select.dataset.key = p.label;
      select.disabled = !!p.loading;
      select.setAttribute('aria-current', String(p.current));
      row.append(select);
      if (state) select.append(node('span', 'stat' + tone, state));
      if (p.pinned && !p.loading && !query) sortable(row, select, p);
      const control = (key, title, icon, click) => {
        const action = button('icon-button', icon, click);
        action.dataset.key = p.label + ':' + key;
        action.title = title + ' · ' + p.name;
        action.setAttribute('aria-label', action.title);
        action.disabled = !!p.loading;
        row.append(action);
        return action;
      };
      const pin = control('pin', p.pinned ? 'Unpin' : 'Pin', p.pinned ? '★' : '☆',
        () => act({type:'pin', label:p.label, pinned:!p.pinned}));
      pin.setAttribute('aria-pressed', String(!!p.pinned));
      const manage = control('history', 'Manage history', '⋯', () => {
        if (p.current) {
          document.querySelector('#sidebar-back').click();
          manageHistory();
        } else switchTo(p, 'history');
      });
      manage.disabled ||= !p.current && !p.agents?.length;
      control('new', 'New chat', '+', () => p.current ? newAgent() : switchTo(p, 'new'));
      groups.push(row);
    }
    if (!groups.length) groups.push(node('div', 'meta empty-list', 'No matching projects.'));
    return groups;
  }

  function hideEmptyLocalGroup() {
    if (switcher && mode !== 'search') return;
    // The existing sidebar reports local misses. Only show that message
    // when the entire search is empty, including saved projects.
    localGroup.hidden = (!!filter.value.trim() || scope !== 'all') && !!tree.children.length &&
      !!localGroup.querySelector('.empty-list');
  }

  function draw() {
    if (dragged) return;
    const query = filter.value.trim().toLowerCase();
    const active = document.activeElement;
    const focused = tree.contains(active) && active.dataset?.key;
    // Follow keyboard moves, but leave the viewport alone for pointer
    // actions and refreshes after the user has scrolled away.
    let follow = false;
    if (mode === 'projects' && focused && active.matches(':focus-visible')) {
      const row = active.getBoundingClientRect(), port = tree.parentElement.getBoundingClientRect();
      follow = row.bottom > port.top && row.top < port.bottom;
    }
    const groups = mode === 'projects' ? projectChoices(query) : [];
    const byId = /^#\d+$/.test(query);
    const peers = !switcher || (mode === 'search' && (query || scope !== 'all')) ? projects : [];
    for (const p of peers) {
      if (p.current) continue;
      const all = (p.agents ?? []).filter(a => (scope === 'all' || (!p.saved && !p.loading)) && matchesScope(a, scope));
      const matches = !query || (!byId && p.name.toLowerCase().includes(query));
      const agents = matches ? all : all.filter(a => byId ? '#' + a.id === query :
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
      header.append(projectLabel(p));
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
    if (switcher) tree.hidden = !groups.length;
    requestAnimationFrame(hideEmptyLocalGroup);
    if (focused) {
      for (const item of tree.querySelectorAll('button')) {
        if (item.dataset.key !== focused || item.disabled || item.closest('[hidden]')) continue;
        // Project actions are hidden until their row is hovered or focused.
        const choice = item.closest('.choice');
        if (choice && !item.getClientRects().length) {
          choice.querySelector('.session').focus({preventScroll:true});
        }
        item.focus({preventScroll:true});
        if (follow) choice?.scrollIntoView({block:'nearest'});
        break;
      }
      if (document.activeElement === document.body) filter.focus({preventScroll:true});
    }
  }

  async function refresh() {
    if (listing) return;
    listing = true;
    try {
      const update = await request({type: 'list', revision});
      if (!update) return;
      const [version, next] = update;
      const names = items => JSON.stringify(items.map(({label, name, path, loading, saved, current}) => [label, name, path, loading, saved, current]));
      const changed = names(next) !== names(projects);
      current = next.find(p => p.current);
      projects = next;
      if (changed) updatePicker();
      if (changed || switcher) renamed();
      draw();
      revision = version;
      if (status.textContent === stale) report('', false);
    } catch { report(stale); }
    finally { listing = false; }
  }
  filter.addEventListener('input', () => {
    draw();
    if (mode === 'projects') tree.parentElement.scrollTop = 0;
  });
  // Local and remote sessions are rendered by different owners. Traverse
  // their visible search results together, leaving project actions to Tab.
  if (switcher) panel.addEventListener('keydown', e => {
    if (e.defaultPrevented || e.isComposing || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const picking = mode === 'projects';
    if (!picking && mode !== 'search') return;
    const input = e.target === filter;
    const target = picking ? e.target.closest('.choice')?.querySelector('.session') : e.target;
    if (!input && !target?.matches('.session')) return;
    if (e.key === 'Escape' && filter.value) {
      e.preventDefault();
      filter.value = '';
      filter.focus();
      // Both owners must discard their matches, even from a focused row.
      filter.dispatchEvent(new Event('input'));
      return;
    }
    if (picking && input && e.key === 'Enter') {
      e.preventDefault();
      if (!e.repeat) tree.querySelector('.session:enabled')?.click();
      return;
    }
    if (tree.hidden || (e.key !== 'ArrowDown' && e.key !== 'ArrowUp')) return;
    const rows = picking ? [...tree.querySelectorAll('.session:enabled')]
      : [...panel.querySelectorAll('.project .session:enabled')].filter(row => !row.closest('[hidden]'));
    const index = rows.indexOf(target);
    if (!input && index < 0) return;
    e.preventDefault();
    const next = e.key === 'ArrowDown' ? rows[index + 1] : input ? rows.at(-1) : rows[index - 1] ?? filter;
    next?.focus();
  }, true);
  filter.addEventListener('keydown', e => {
    if (e.defaultPrevented || e.shiftKey) return;
    if (e.key === 'Escape') { requestAnimationFrame(draw); return; }
    if (mode === 'projects') return;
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
    if (e.defaultPrevented || e.isComposing || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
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
    mode(next) {
      mode = next;
      filter.title = mode === 'projects'
        ? 'Search by folder name or path. Use arrow keys to browse, Enter to open and Esc to clear.'
        : chatHelp;
      panel.querySelector('.project-heading').hidden = mode !== 'projects';
      draw();
    },
    get peers() { return projects; },
    openInbox(p, id) { switchTo(p, { inbox:id }); },
    openChat(p, id) { switchTo(p, { chat:id }); },
    get name() { return current?.name; },
    currentLabel() { return current && projectLabel(current); },
    activityName(p = current) {
      if (!p) return;
      const {folder, parent} = identity(p);
      return parent ? parent + ' › ' + folder : folder;
    },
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
        updated_at_ms: s.updated_at_ms, pending_questions: s.pending_questions ?? 0,
        completion_status: s.completion_status, task_ended_at_ms: s.task_ended_at_ms,
        run_started_at_ms: s.run_started_at_ms, progress_done: s.todos?.completed ?? 0,
        progress_total: s.todos?.total ?? 0, progress_cancelled: s.todos?.cancelled ?? 0,
        changed_files: s.changed_files, checks_failed: s.completion_verification?.status === 'failed',
        checks_passed:s.completion_verification?.passed ?? 0, checks_total:s.completion_verification?.total ?? 0,
        verified:s.completion_verification?.status === 'passed' && s.completion_verification?.freshness === 'fresh',
        quiet_minutes:s.quiet_minutes ?? 0,
      })).sort((a, b) => b.updated_at_ms - a.updated_at_ms) ?? null;
      const key = JSON.stringify(agents);
      if (published === key) return;
      published = key;
      own = agents ?? [];
      if (mode === 'projects') draw();
      request({type: 'publish', agents}).catch(() => { published = undefined; });
    },
  };
};
