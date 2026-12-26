const goalSidebar = (() => {
  labels.home = '홈'
  paths.home = 'M3 10.5 12 3l9 7.5V20q0 1-1 1h-5v-7H9v7H4q-1 0-1-1z'
  paths.dock = 'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2ZM9 3v18'
  paths.funnel = 'M10 20a1 1 0 0 0 .553.895l2 1A1 1 0 0 0 14 21v-7a2 2 0 0 1 .517-1.341L21.74 4.67A1 1 0 0 0 21 3H3a1 1 0 0 0-.742 1.67l7.225 7.989A2 2 0 0 1 10 14z'
  paths.chart = 'M3 3v16a2 2 0 0 0 2 2h16m0-12-5 5-4-4-3 3'
  paths.help = 'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M9 9.5a3 2.5 0 0 1 6 0c0 2-2 2-3 3.5M12 17h.01'
  paths.bookmark =
    'M17 3a2 2 0 0 1 2 2v15a1 1 0 0 1-1.496.868l-4.512-2.578a2 2 0 0 0-1.984 0l-4.512 2.578A1 1 0 0 1 5 20V5a2 2 0 0 1 2-2z'
  let prefs = {}
  try {
    prefs = JSON.parse(localStorage.getItem(storeKey)) || {}
  } catch {}
  const folded = new Set(Array.isArray(prefs.folded) ? prefs.folded : [])
  // The list's own button folds it to a strip of faces, and that choice is kept. In a window too narrow for the list, a chat
  // and its agent's panel, the panel folds it until it closes; `held` is the person unfolding it meanwhile.
  let open = prefs.open ?? true,
    held = false
  const changeWidth = () => {
    linked = null
    if (!mobile.matches && current.page === 'home') open = true
  }
  let owner = null,
    soloFold = false,
    linked = null,
    press = null,
    suppress = null,
    railY = 0,
    treeY = 0,
    previousRoute,
    mountedWidth,
    lastFocus
  const save = () => {
    try {
      localStorage.setItem(storeKey, JSON.stringify({ open, folded: [...folded] }))
    } catch {}
  }
  const layer = $('#goal-layer')
  const control = (cmd, text, label = '', cls = '', extra = '') =>
    `<button type="button" data-g="${cmd}" class="${cls}" ${label ? `title="${esc(label)}" aria-label="${esc(label)}"` : ''} ${extra}>${text}</button>`
  const tool = (cmd, i, label, pressed) =>
    control(cmd, icon(i), label, 'g-icon', pressed === undefined ? '' : `aria-pressed="${pressed}"`)
  // The face row above the list narrows it to one agent, the same on desktop and phone. The rail holds destinations only.
  const people = () =>
    `<div class="goal-people">${control('reset', icon('more'), '전체 에이전트', 'g-all', `aria-pressed="${owner === null}"`)}${names
      .map((n, a) =>
        control('owner:' + a, portrait(a), owner === a ? n + ' 필터 해제' : n + ' 목표만 보기', 'g-profile', `aria-pressed="${owner === a}"`),
      )
      .join('')}</div>`
  // Home holds the conversations, the goals and the to-dos: the list stands beside these pages only.
  const atHome = () => ['talk', 'goal', 'todo'].includes(page)
  const beside = () => page === 'talk' && besideChat.includes(current.sub)
  const squeezed = () => beside() && innerWidth <= 1042
  const listOpen = () => (squeezed() ? held : open)
  const listWidth = () => {
    if (!atHome()) return '0px'
    if (!listOpen()) return 'var(--list-folded)'
    if (beside() && innerWidth <= 1625) return 'var(--list-beside)'
    return innerWidth > 1120 ? 'var(--list)' : 'var(--list-narrow)'
  }
  const foldButton = () =>
    control('width', icon('dock'), listOpen() ? '목표 목록 접기' : '목표 목록 펼치기', 'g-icon g-resize', `aria-expanded="${listOpen()}"`)
  const mini = () => {
    const navButton = (k) =>
      btn('go:' + k, icon(k), page === k || (k === 'home' && atHome()) || (k === 'feed' && page === 'world') || (k === 'settings' && page === 'nodes') ? 'active' : '', labels[k])
    const pinned = pinnedTools()
    const pins = pinned.length
      ? `<button type="button" popovertarget="g-pins" aria-haspopup="menu" aria-label="핀 고정" title="핀 고정">${icon('panel')}</button><div id="g-pins" class="g-pins" role="menu" aria-label="핀 고정" popover>${pinned.map(([t, i]) => btn('tool:' + i, `${icon('panel')}<span>${esc(t.title)}</span>`)).join('')}</div>`
      : ''
    return `<div class="g-mini">${btn('go:home', brandSymbol(), 'g-brand', 'LINA 홈')}<nav>${['home', 'feed', 'desk', 'search', 'settings'].map(navButton).join('')}${pins}</nav><div class="g-end">${profileButton('')}</div></div>`
  }
  const kept = (a) => goals.filter((g) => g.a === a)
  const tones = { '작업 중': 'online', 온라인: 'online', 오프라인: 'offline' }
  const taskRow = (cls, count) =>
    btn('go:todo', `${icon('todo')}<span>내 할 일</span>${count}`, cls + (page === 'todo' ? ' active' : ''), `내 할 일 ${openTasks()}`)
  const strip = () =>
    `<div class="g-strip" aria-label="목표">${foldButton()}${taskRow('g-cell', `<small>${openTasks()}</small>`)}${names
      .map((n, a) =>
        btn('talk:' + a, `${portrait(a)}<small>${kept(a).length}</small>`, 'g-cell' + (page === 'talk' && agent === a ? ' active' : ''), `${n} 대화 · 목표 ${kept(a).length}`),
      )
      .join('')}</div>`
  const group = (a, list) => {
    const shown = owner === a ? !soloFold : !folded.has(a)
    return `<section class="g-group" data-owner="${a}"><div class="g-grouphead">${control('fold:' + a, icon(shown ? 'down' : 'next'), names[a] + (shown ? ' 접기' : ' 펼치기'), 'g-fold', `aria-expanded="${shown}"`)}${btn('talk:' + a, `${portrait(a)}<span class="g-who"><b>${names[a]}</b><i class="g-state" data-tone="${tones[agents[a][3]]}">${agents[a][3]}</i><small>${list.length}</small><span class="g-last">${esc(messages[a].at(-1)?.text || agents[a][2])}</span></span>`, 'g-chat' + (page === 'talk' && agent === a ? ' active' : ''), names[a] + ' 대화')}</div>${shown ? `<div class="g-branch">${list.map((g) => `<div class="g-item${current.route === 'goal/' + g.id ? ' chosen' : ''}" data-goal="${g.id}">${control('show:' + g.id, `<span>${g.title}</span><small class="${pending(g) ? 'g-wait' : ''}">${goalStatus(g)}</small>`, '', 'g-row', `aria-label="${g.title} · ${goalStatus(g)}" aria-current="${current.route === 'goal/' + g.id ? 'page' : 'false'}" title="${g.title}"`)}${tool('link:' + g.id, 'link', g.title + (linked === g.id ? ' · 관련 작업 닫기' : ' · 관련 작업 보기'), linked === g.id)}</div>`).join('')}</div>` : ''}</section>`
  }
  // The filter says whose goals it hides and takes itself off.
  const hiddenNote = () => {
    if (owner === null || mobile.matches) return ''
    const others = names.filter((_, a) => a !== owner && kept(a).length)
    const count = goals.length - kept(owner).length
    return count ? `<div class="g-note">${icon('funnel')}<span>${others.join(', ')} 목표 ${count}개 숨김</span>${control('reset', '필터 해제')}</div>` : ''
  }
  const tree = () => {
    return `<div class="g-tree" aria-label="목표">${mobile.matches ? '' : `<div class="g-head"><h2>홈</h2>${foldButton()}</div>`}${people()}${taskRow('g-mine', `<small>${openTasks()}</small>`)}<div class="g-list">${
      names
        // Every agent keeps its group, so its conversation stays one tap away even with nothing open.
        .map((n, a) => (owner === null || owner === a ? group(a, kept(a)) : ''))
        .join('')
    }${hiddenNote()}</div></div>`
  }
  function isAncestor(ancestor, id) {
    for (let p = goals[id]; p.parent != null; p = goals[p.parent]) if (p.parent === ancestor) return true
    return false
  }
  function relatives(id) {
    return goals.filter((g) => g.id === id || isAncestor(g.id, id) || isAncestor(id, g.id))
  }
  function clearMarks() {
    document.querySelectorAll('.g-lit, .g-linked').forEach((n) => n.classList.remove('g-lit', 'g-linked'))
  }
  function connections(id) {
    const set = relatives(id),
      assets = [...new Set(set.flatMap((g) => g.files))]
    return `<h2>연결된 목표</h2>${set.map((g) => btn('go:goal/' + g.id, `${portrait(g.a)}<span>${g.title}<small>${names[g.a]} · ${g.id === id ? '선택한 목표' : isAncestor(g.id, id) ? '상위 목표' : '하위 목표'}</small></span>`, 'g-connection' + (g.id === id ? ' origin' : ''))).join('')}<h3>연관 결과물</h3>${assets.map((i) => btn('go:desk/' + i, icon('desk') + files[i].name, 'g-step')).join('')}`
  }
  // Beside its row on a desktop: the way to the goal's progress, its open question, its plan, then the goals it links.
  function relatedPanel(id) {
    const g = goals[id],
      ask = pending(g) ? decision(g) : null,
      linked = relatives(id).filter((other) => other.id !== id)
    const pill = (word, tone = '') => `<small class="g-pill" data-tone="${tone}">${word}</small>`
    const step = (title, i) => {
      const [state, word, tone] =
        i < g.done ? ['done', '완료'] : i > g.done ? ['planned', '예정'] : ask ? ['waiting', '대기', 'wait'] : ['running', '진행 중', 'active']
      return `<li><i data-state="${state}">${state === 'done' ? icon('check') : ''}</i><span><b>${title}</b><small>${names[g.a]}</small></span>${pill(word, tone)}</li>`
    }
    return `<div class="g-scroll"><h2>${g.title} · 관련 작업</h2>${btn('goal:' + id, `${icon('chart')}<span>진행 상황과 결과물</span>${icon('next')}`, 'g-progress')}${ask ? btn('go:todo', `${icon('help')}<span>${esc(ask.title)}</span>${pill('답 대기', 'wait')}`, 'g-ask') : ''}<h3>계획</h3><ol>${g.steps.map(step).join('')}</ol>${linked.length ? `<h3>연결된 목표</h3>${linked.map((other) => btn('goal:' + other.id, `${portrait(other.a)}<span>${other.title}</span><small>${isAncestor(other.id, id) ? '상위 목표' : '하위 목표'}</small>`)).join('')}` : ''}</div>`
  }
  // Level with its row and inside the window. The tail leaves when the row is folded away or scrolled out.
  function place() {
    const detail = layer.querySelector('.g-beside:not([hidden])')
    if (!detail) return
    const list = layer.querySelector('.g-list'),
      row = list?.querySelector(`[data-goal="${press?.active ? press.id : linked}"]`)?.getBoundingClientRect(),
      view = list?.getBoundingClientRect(),
      at = row && row.top + row.height / 2,
      seen = row && at >= view.top && at <= view.bottom
    detail.classList.toggle('g-loose', !seen)
    if (!row) return
    const top = Math.max(16, Math.min(Math.max(view.top, Math.min(at, view.bottom)) - 28, innerHeight - detail.offsetHeight - 16))
    detail.style.top = top + 'px'
    detail.style.setProperty('--tail', Math.min(at - top, detail.offsetHeight - 20) + 'px')
  }
  layer.addEventListener('scroll', place, true)
  window.addEventListener('resize', place)
  // Desk scrolls under the rail. Pins float over both strips, and related work can stay open across an automatic fold.
  function placeName() {
    const button = document.activeElement
    if (!button?.matches(':is(.g-mini, .g-strip) button[aria-label]')) return
    const beside = (menu) => {
      const at = button.getBoundingClientRect()
      const box = menu.getBoundingClientRect()
      const clip = menu.closest('.deskSide, main')?.getBoundingClientRect()
      return Math.max(at.top, box.top, clip?.top ?? 0) < Math.min(at.bottom, box.bottom, clip?.bottom ?? innerHeight)
    }
    const menus = [...document.querySelectorAll('.deskMenu, .g-pins:popover-open')]
    // Only the longer profile and strip names reach the edge of the folded list.
    if (button.closest('.g-strip, .g-end') && layer.querySelector('.g-strip')) {
      const detail = layer.querySelector('.g-detail:not([hidden])')
      if (detail) menus.push(detail)
    }
    button.toggleAttribute('data-beside', menus.some(beside))
  }
  layer.addEventListener('focusin', placeName)
  layer.addEventListener('toggle', placeName, true)
  document.addEventListener('scroll', placeName, true)
  window.addEventListener('resize', placeName)
  const scroller = () => layer.querySelector('.g-scroll') ?? layer.querySelector('.g-detail')
  function showLinks(id) {
    clearMarks()
    const set = relatives(id),
      assets = [...new Set(set.flatMap((g) => g.files))]
    for (const g of set)
      document
        .querySelectorAll(`[data-goal="${g.id}"], [data-owner="${g.a}"] .g-chat`)
        .forEach((n) => n.classList.add('g-lit'))
    for (const i of assets)
      host
        .querySelectorAll(`[data-do="file:${i}"], [data-item="desk/${i}"]`)
        .forEach((n) => (n.closest('.inspector') || n).classList.add('g-lit'))
    return mobile.matches ? connections(id) : relatedPanel(id)
  }
  function paintDetail() {
    clearMarks()
    const detail = layer.querySelector('.g-detail')
    if (!detail) return
    const id = press?.active ? press.id : linked
    detail.hidden = id === null
    detail.classList.toggle('g-peek', id !== null)
    detail.classList.toggle('g-held', !!press?.active)
    if (detail.hidden) {
      detail.innerHTML = ''
      return
    }
    detail.innerHTML = tool('dismiss', 'close', '관련 작업 닫기') + showLinks(id)
    if (linked !== null) document.querySelector(`#goal-board [data-goal="${linked}"]`)?.classList.add('g-linked')
    detail.scrollTop = 0
    place()
  }
  const rowOf = (id) => layer.querySelector(`[data-g="show:${id}"]`)
  const menuOf = () => layer.querySelector('.g-menu:not([hidden])')
  // A right-click on a goal's row, or Shift+F10 on it, opens its menu over the list's edge.
  function openMenu(id) {
    const menu = layer.querySelector('.g-menu')
    menu.innerHTML = `<b>${goals[id].title}</b>${[
      ['link', 'link', linked === id ? '관련 작업 닫기' : '관련 작업 보기'],
      ['quote', 'bookmark', '대화에 인용'],
      ['rename', 'pencil', '이름 바꾸기'],
    ]
      .map(([cmd, sign, label]) => control(cmd + ':' + id, icon(sign) + label, '', '', 'role="menuitem" tabindex="-1"'))
      .join('')}`
    menu.setAttribute('aria-label', goals[id].title)
    menu.dataset.for = id
    menu.hidden = false
    rowOf(id).closest('.g-item').classList.add('g-open')
    menu.style.top = Math.max(16, Math.min(rowOf(id).closest('.g-item').getBoundingClientRect().top + 3, innerHeight - menu.offsetHeight - 16)) + 'px'
    menu.querySelector('button').focus({ preventScroll: true })
  }
  function closeMenu(refocus = false) {
    const menu = menuOf()
    if (!menu) return
    menu.hidden = true
    layer.querySelector('.g-open')?.classList.remove('g-open')
    if (refocus) rowOf(menu.dataset.for)?.focus({ preventScroll: true })
  }
  function rename(id) {
    const row = rowOf(id),
      field = document.createElement('input')
    field.value = goals[id].title
    field.className = 'g-rename'
    field.setAttribute('aria-label', '목표 이름')
    let open = true
    const close = (save, refocus) => {
      if (!open) return
      open = false
      // Titles are drawn as markup, so the field keeps none of its characters.
      const text = field.value.replace(/[<>&"]/g, '').trim()
      if (save && text) goals[id].title = text
      refresh()
      if (refocus) rowOf(id)?.focus({ preventScroll: true })
    }
    field.addEventListener('keydown', (e) => {
      e.stopPropagation()
      if (e.isComposing) return
      if (e.key === 'Enter' || e.key === 'Escape') close(e.key === 'Enter', true)
    })
    field.addEventListener('blur', () => close(true, false))
    row.replaceWith(field)
    field.focus()
  }
  function updateTree(focus = '') {
    if (mobile.matches) {
      const list = host.querySelector('.phone-goals')
      if (!list) return
      const main = host.querySelector('main'),
        scroll = main.scrollTop
      list.innerHTML = tree()
      main.scrollTop = scroll
      list.querySelector(`[data-g="${focus}"]`)?.focus({ preventScroll: true })
      return
    }
    const treeBox = $('#goal-board')
    if (!treeBox) return
    treeY = treeBox.querySelector('.g-list')?.scrollTop ?? treeY
    railY = treeBox.querySelector('.g-mini')?.scrollTop ?? railY
    const listed = atHome() && listOpen()
    treeBox.innerHTML = mini() + (listed ? tree() : atHome() ? strip() : '')
    treeBox.querySelector('.g-mini').scrollTop = railY
    if (listed) treeBox.querySelector('.g-list').scrollTop = treeY
    if (focus) treeBox.querySelector(`[data-g="${focus}"]`)?.focus({ preventScroll: true })
    paintDetail()
  }
  function mount() {
    if (press) finish()
    if (previousRoute !== current.route) linked = null
    previousRoute = current.route
    clearMarks()
    railY = layer.querySelector('.g-mini')?.scrollTop ?? railY
    treeY = layer.querySelector('.g-list')?.scrollTop ?? treeY
    if (mobile.matches || m4 || page === 'pair') {
      host.style.paddingLeft = ''
      layer.innerHTML =
        mobile.matches && page === 'home'
          ? '<section class="g-detail g-phone-preview" hidden></section>'
          : ''
      return
    }
    if (!squeezed()) held = false
    mountedWidth = listWidth()
    const width = `calc(var(--rail-width) + 8px + ${mountedWidth})`
    host.style.paddingLeft = width
    layer.style.setProperty('--g-width', width)
    layer.innerHTML = `<div id="goal-board"${atHome() ? ' class="has-list"' : ''} role="complementary" aria-label="에이전트별 목표"></div><section class="g-detail g-beside" aria-label="관련 작업" hidden></section><div class="g-menu" role="menu" hidden></div>`
    updateTree()
  }
  function dismiss() {
    if (linked !== null) linked = null
    else if (mobile.matches && page === 'related') return back()
    else return
    updateTree(lastFocus)
  }
  window.addEventListener('resize', () => {
    if (!squeezed()) held = false
    if (!mobile.matches && !m4 && layer.querySelector('#goal-board') && listWidth() !== mountedWidth) mount()
  })
  document.addEventListener('click', (e) => {
    const src = e.target.closest('[data-g]')
    if (!src) return
    const cmd = src.dataset.g,
      [k, v] = cmd.split(':'),
      i = Number(v)
    if (suppress === src) {
      suppress = null
      return
    }
    if (k === 'width') {
      if (squeezed()) held = !held
      else open = !open
      linked = null
      save()
      mount()
      layer.querySelector('[data-g="width"]').focus({ preventScroll: true })
      return
    }
    if (k === 'dismiss') return dismiss()
    closeMenu(true)
    if (k === 'rename') return rename(i)
    if (k === 'quote') {
      const { a } = goals[i]
      oneShotGoals.set('agent:' + a, goals[i])
      if (current.route === 'talk/' + a) refresh()
      else go('talk/' + a)
      return
    }
    if (k === 'fold') {
      if (owner === i) soloFold = !soloFold
      else {
        folded.has(i) ? folded.delete(i) : folded.add(i)
        save()
      }
    }
    if (k === 'owner' || k === 'reset') {
      owner = k === 'reset' || owner === i ? null : i
      soloFold = false
      linked = null
      treeY = 0
      const scroller = mobile.matches ? host.querySelector('main') : layer.querySelector('.g-list')
      scroller.scrollTop = 0
    }
    if (k === 'show') {
      linked = null
      if (current.route === 'goal/' + i) {
        updateTree(cmd)
        return
      }
      go('goal/' + i)
      return
    }
    if (k === 'link' && mobile.matches) return go('related/' + i)
    if (k === 'link') {
      linked = linked === i ? null : i
      lastFocus = cmd
    }
    updateTree(cmd)
    if (k === 'link' && linked !== null && !e.detail)
      layer.querySelector('[data-g="dismiss"]').focus({ preventScroll: true })
  })
  function finish() {
    if (!press) return
    clearTimeout(press.timer)
    const prev = press
    press = null
    if (prev.active) {
      suppress = prev.btn
      setTimeout(() => {
        if (suppress === prev.btn) suppress = null
      }, 450)
      paintDetail()
      const detail = scroller()
      if (detail) detail.scrollTop = prev.y
    }
  }
  document.addEventListener('pointerdown', (e) => {
    finish()
    suppress = null
    if (!e.target.closest('.g-menu')) closeMenu()
    const b = e.target.closest('.g-item button')
    if (!b || e.button !== 0) return
    if (!mobile.matches && e.pointerType === 'mouse') return
    press = { btn: b, id: +b.closest('[data-goal]').dataset.goal, x: e.clientX, y: e.clientY, active: false }
    press.timer = setTimeout(() => {
      if (!mobile.matches) {
        const { btn: held, id } = press
        press = null
        suppress = held
        openMenu(id)
        return
      }
      press.active = true
      press.y = scroller().scrollTop
      paintDetail()
    }, 360)
  })
  document.addEventListener('pointermove', (e) => {
    if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > 9) finish()
  })
  for (const event of ['pointerup', 'pointercancel', 'blur', 'pagehide'])
    window.addEventListener(event, finish)
  document.addEventListener('contextmenu', (e) => {
    const row = e.target.closest('.g-item button')
    if (row || e.target.closest('.g-menu')) e.preventDefault()
    if (row && !mobile.matches) openMenu(+row.closest('[data-goal]').dataset.goal)
  })
  document.addEventListener('keydown', (e) => {
    if (m4 || (!mobile.matches && !listOpen()) || $('#share').open || $('#profile-menu').open || e.isComposing) return
    if (e.key === 'Enter') suppress = null
    const menu = menuOf()
    if (menu) {
      const items = [...menu.querySelectorAll('button')],
        now = items.indexOf(document.activeElement),
        next = { ArrowDown: now + 1, ArrowUp: now - 1, Home: 0, End: items.length - 1 }[e.key]
      if (e.key === 'Escape' || e.key === 'Tab') closeMenu(true)
      if (next !== undefined) items.at(next % items.length).focus()
      if (e.key === 'Escape' || next !== undefined) e.preventDefault()
      return
    }
    const row = !mobile.matches && e.target.closest('.g-item button')
    if (row && (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey))) {
      e.preventDefault()
      return openMenu(+row.closest('[data-goal]').dataset.goal)
    }
    if (e.key === 'Escape') {
      e.preventDefault()
      if (press) finish()
      else dismiss()
    }
    if (e.key === ' ' && e.target.closest('.g-item button')) {
      e.preventDefault()
      if (e.repeat) return
      press = {
        btn: e.target,
        id: +e.target.closest('[data-goal]').dataset.goal,
        active: true,
        y: scroller().scrollTop,
      }
      paintDetail()
    }
  })
  document.addEventListener('keyup', (e) => {
    if (e.key === ' ' && press) {
      e.preventDefault()
      finish()
    }
  })
  return { mount, changeWidth, mini, tree, connections }
})()
