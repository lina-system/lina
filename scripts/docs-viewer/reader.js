(() => {
  'use strict';
  const one = (s, root = document) => root.querySelector(s);
  const all = (s, root = document) => Array.from(root.querySelectorAll(s));
  const page = document.body.dataset.page;
  const home = page === 'index';
  const params = new URLSearchParams(location.search);
  let view = params.get('view');
  const article = one('article');
  const anchor = () => {
    try {
      return document.getElementById(decodeURIComponent(location.hash.slice(1)));
    } catch {
      return null;
    }
  };
  if (article) {
    const choices = new Map(all('template[data-mode]').map((t) => [t.dataset.mode, t]));
    const alert = one('.alert');
    function warn(text) {
      alert.hidden = false;
      alert.textContent = text;
    }
    let id = '';
    try {
      id = decodeURIComponent(location.hash.slice(1));
    } catch {}
    const contains = (v) => choices.get(v)?.content.getElementById(id);
    if (!view) {
      view = article.dataset.default;
      if (/^L\d+$/.test(id) && contains('review')) view = 'review';
      else if (id && !contains(view)) view = [...choices.keys()].find(contains) ?? view;
    }
    if (!choices.has(view)) {
      warn('요청한 판이 없어 기본 문서를 엽니다.');
      view = article.dataset.default;
    }
    const mode = choices.get(view);
    article.replaceChildren(mode.content.cloneNode(true));
    article.lang = mode.dataset.language;
    article.dataset.version = mode.dataset.version;
    one('.status').textContent = mode.dataset.label;
    one('[data-view="' + view + '"]')?.setAttribute('aria-current', 'page');
    document.body.dataset.view = view;
    if (id && id !== 'top' && !anchor()) warn('이 판에서 링크한 문단을 찾지 못했습니다.');
    else if (params.get('v') && params.get('v') !== article.dataset.version)
      warn('링크를 복사한 뒤 문서가 바뀌었습니다.');
    const peer = one('[data-peer]');
    const pointToPeer = () => {
      if (!peer || !peer.dataset.modes.split(' ').includes(view)) return;
      const target = anchor()?.dataset.peerId;
      peer.href = peer.dataset.peer + '?view=' + view + (target ? '#' + encodeURIComponent(target) : '');
    };
    pointToPeer();
    addEventListener('hashchange', pointToPeer);
    const raw = one('[data-raw]');
    const source = one('pre.source');
    raw.hidden = view.startsWith('changes');
    raw.addEventListener('click', () => {
      source.textContent = mode.nextElementSibling.content.textContent;
      article.hidden = !article.hidden;
      source.hidden = !article.hidden;
      raw.textContent = article.hidden ? '읽기' : 'Markdown';
      raw.setAttribute('aria-pressed', String(article.hidden));
      for (const el of [copyMode, toc, compact])
        el.hidden = article.hidden || (el !== copyMode && !headings.length);
    });
    const copyMode = one('.copy-mode');
    const toast = one('.toast');
    let timer;
    copyMode.addEventListener('click', () => {
      const on = article.classList.toggle('show-links');
      copyMode.setAttribute('aria-pressed', String(on));
      copyMode.textContent = on ? '링크 닫기' : '문단 링크';
    });
    function enableCopy(node, fragment) {
      const link = document.createElement('a');
      link.className = 'copy-link';
      link.title = '이 문단 링크 복사';
      link.setAttribute('aria-label', link.title);
      link.href = `?view=${view}&v=${article.dataset.version}#${encodeURIComponent(fragment)}`;
      link.addEventListener('click', async (e) => {
        if (e.ctrlKey || e.metaKey || e.shiftKey) return;
        e.preventDefault();
        try {
          await navigator.clipboard.writeText(link.href);
          toast.textContent = '문단 링크를 복사했습니다.';
        } catch {
          try {
            history.replaceState(null, '', link.href);
          } catch {
            location.href = link.href;
          }
          toast.textContent = '주소창에서 이 문단의 링크를 복사하세요.';
        }
        toast.hidden = false;
        clearTimeout(timer);
        timer = setTimeout(() => (toast.hidden = true), 2500);
      });
      node.classList.add('copyable');
      node.prepend(link);
    }
    for (const h of all('h1[id],h2[id],h3[id],h4[id],h5[id],h6[id]', article)) enableCopy(h, h.id);
    for (const part of all('.passage', article)) {
      if (!one('h1,h2,h3,h4,h5,h6', part)) enableCopy(part, part.id);
    }
    const headings = all('h2[id],h3[id]', article);
    const toc = one('.toc');
    const compact = one('.compact-toc');
    if (!headings.length) toc.hidden = compact.hidden = true;
    const links = headings.map((h) => {
      const a = document.createElement('a');
      a.href = '#' + h.id;
      a.textContent = h.textContent;
      if (h.tagName === 'H3') a.className = 'nested';
      toc.append(a);
      one('nav', compact).append(a.cloneNode(true));
      return a;
    });
    compact.addEventListener('click', (e) => {
      if (e.target.closest('a')) compact.open = false;
    });
    let active = -1;
    function markHeading() {
      const index = headings.findLastIndex((h) => h.getBoundingClientRect().top <= 150);
      if (index === active) return;
      links[active]?.removeAttribute('aria-current');
      active = index;
      if (index < 0) return;
      const link = links[active];
      link.setAttribute('aria-current', 'location');
      if (link.offsetTop < toc.scrollTop || link.offsetTop + link.offsetHeight > toc.scrollTop + toc.clientHeight)
        toc.scrollTop = link.offsetTop - 30;
    }
    addEventListener('scroll', markHeading, { passive: true });
    markHeading();
  }

  const ui = one('.explorer');
  const search = one('input[type=search]', ui);
  const scroll = one('.scrolltree');
  const dirs = all('details[data-dir]', ui);
  const folderOrder = dirs.slice().reverse();
  const files = all('.leaf', ui);
  const current = one('[aria-current="page"]', ui)?.closest('.leaf');
  const tabs = all('[data-filter]');
  const fold = one('[data-fold]');
  const key = 'lina-documents-v2:' + location.pathname.replace(/[^/]*$/, '');
  let saved = {};
  try {
    saved = JSON.parse(sessionStorage.getItem(key)) || {};
  } catch {}
  let scope = tabs.some((t) => t.dataset.filter === saved.scope) ? saved.scope : ui.dataset.scope;
  if (current && !current.dataset.scopes.split(' ').includes(scope)) scope = ui.dataset.scope;
  const directScope =
    home && (new URLSearchParams(location.search).get('scope') || (location.pathname.endsWith('/') ? 'all' : ''));
  if (directScope && tabs.some((tab) => tab.dataset.filter === directScope)) {
    scope = directScope;
    delete saved[scope];
  }
  const state = () => (saved[scope] ??= { closed: [], query: '', scroll: 0 });
  function persist() {
    saved.scope = scope;
    try {
      sessionStorage.setItem(key, JSON.stringify(saved));
    } catch {}
  }
  const normalized = (v) => v.trim().normalize().toLowerCase();
  function remember() {
    if (!home) state().scroll = scroll.scrollTop;
    if (!normalized(search.value)) state().closed = dirs.filter((d) => !d.open).map((d) => d.dataset.dir);
    state().query = search.value;
    persist();
  }
  function foldLabel() {
    fold.textContent = dirs.some((d) => !d.parentElement.hidden && d.open) ? '모두 접기' : '모두 펼치기';
  }
  function show({ reveal = false, resetScroll = false } = {}) {
    ui.dataset.scope = scope;
    for (const topic of all('[data-topic]')) topic.hidden = topic.dataset.topic !== scope;
    for (const tab of tabs) tab.setAttribute('aria-pressed', String(tab.dataset.filter === scope));
    const q = normalized(search.value);
    let count = 0;
    for (const row of files) {
      row.hidden =
        !row.dataset.scopes.split(' ').includes(scope) ||
        !q.split(/\s+/).every((word) => row.dataset.search.includes(word));
      if (!row.hidden) count++;
    }
    for (const dir of folderOrder) {
      const n = all('.leaf:not([hidden])', dir).length;
      dir.parentElement.hidden = !n;
      one('summary small', dir).textContent = n;
      dir.open = !!q || !state().closed.includes(dir.dataset.dir) || (reveal && dir.contains(current));
    }
    one('.empty').hidden = count > 0;
    one('[role=status]', ui).textContent = q ? `${count}개 검색됨` : `${count}개`;
    fold.hidden = !dirs.some((d) => !d.parentElement.hidden);
    foldLabel();
    if (!home) {
      scroll.scrollTop = resetScroll ? 0 : state().scroll;
      if (reveal && current && !current.hidden) revealCurrent();
    }
    persist();
  }
  function revealCurrent() {
    if (!current || !scroll.clientHeight) return;
    const box = current.getBoundingClientRect(),
      area = scroll.getBoundingClientRect();
    if (box.bottom > area.bottom || box.top < area.top)
      scroll.scrollTop += box.top - area.top - area.height * 0.38;
  }
  function revealHash() {
    const item = anchor();
    if (!item) return;
    if (home && item.closest('.tree')) {
      const file = item.closest('.leaf');
      const folder = item.closest('.branch');
      if (file?.hidden || folder?.hidden) {
        scope = 'all';
        search.value = '';
        state().query = '';
        show();
      }
      for (const dir of dirs) if (dir.contains(item)) dir.open = true;
      remember();
    }
    if (!home && item.closest('#shelf')) return;
    item.scrollIntoView({ block: home ? 'center' : 'start' });
  }
  search.value = state().query;
  if (
    current &&
    !normalized(search.value)
      .split(/\s+/)
      .every((word) => current.dataset.search.includes(word))
  )
    search.value = state().query = '';
  show({ reveal: true });
  for (const tab of tabs)
    tab.addEventListener('click', () => {
      remember();
      scope = tab.dataset.filter;
      if (!home && scope.startsWith('group-')) {
        location.href = 'index.html?scope=' + scope;
        return;
      }
      if (home && location.protocol !== 'file:') history.replaceState(null, '', '?scope=' + scope);
      search.value = state().query;
      show({ reveal: true });
    });
  function filter() {
    state().query = search.value;
    show({ resetScroll: true });
  }
  search.addEventListener('input', filter);
  one('[data-reset]').addEventListener('click', () => {
    search.value = '';
    filter();
    search.focus();
  });
  fold.addEventListener('click', () => {
    const expand = !dirs.some((d) => !d.parentElement.hidden && d.open);
    for (const dir of dirs) if (!dir.parentElement.hidden) dir.open = expand;
    foldLabel();
    remember();
  });
  for (const dir of dirs) dir.addEventListener('toggle', foldLabel);
  if (!home) {
    const trigger = one('.open-tree');
    const drawer = one('#shelf');
    const small = matchMedia('(max-width: 920px)');
    function toggleDrawer(open, focus = true) {
      document.body.classList.toggle('drawer', open);
      trigger.setAttribute('aria-expanded', String(open));
      drawer.inert = small.matches && !open;
      for (const e of all('header,main,.toc')) e.inert = open;
      if (open) {
        scroll.scrollTop = state().scroll;
        revealCurrent();
        one('.close-tree').focus();
      } else if (focus) trigger.focus();
    }
    trigger.addEventListener('click', () => toggleDrawer(true));
    for (const el of all('.close-tree,.scrim'))
      el.addEventListener('click', () => {
        remember();
        toggleDrawer(false);
      });
    addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && document.body.classList.contains('drawer')) toggleDrawer(false);
    });
    small.addEventListener('change', () => toggleDrawer(false, false));
    toggleDrawer(false, false);
  }
  document.addEventListener(
    'click',
    (e) => {
      if (e.target.closest('a')) remember();
    },
    true,
  );
  addEventListener('pagehide', remember);
  addEventListener('hashchange', () => {
    if (article && !params.has('view') && !anchor() && location.hash) {
      let id;
      try {
        id = decodeURIComponent(location.hash.slice(1));
      } catch {
        return;
      }
      if (all('template[data-mode]').some((t) => t.content.getElementById(id))) {
        location.reload();
        return;
      }
    }
    revealHash();
  });
  if (location.hash) {
    history.scrollRestoration = 'manual';
    requestAnimationFrame(revealHash);
    addEventListener('pageshow', () => requestAnimationFrame(revealHash), { once: true });
  }
})();
