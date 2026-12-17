const goalSidebar = (() => {
  Object.assign(paths, {
    dock: 'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2ZM9 3v18m4-12 3 3-3 3',
    pin: 'M15 3l6 6-2 1-4 4-1 5-9-9 5-1 4-4zM9 15l-6 6',
  })
  paths.people =
    'M2 20v-2a6 6 0 0 1 12 0v2M11.5 7a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0M15 4a3 3 0 0 1 0 6M16 13a6 6 0 0 1 6 6v1'
  paths.solo = 'M8 3H4v4m12-4h4v4M4 17v4h4m12-4v4h-4M16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0'
  paths.undock = 'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2ZM9 3v18m7-12-3 3 3 3'
  let prefs = {}
  try {
    prefs = JSON.parse(localStorage.getItem(storeKey)) || {}
  } catch {}
  const folded = new Set(Array.isArray(prefs.folded) ? prefs.folded : [])
  let pin = prefs.pin ?? true,
    wideNav = !!prefs.wideNav,
    hidden = !!prefs.hidden && !pin
  // Pinning retains the list across visits. Only the close button hides it during navigation.
  let open = !hidden
  const changeWidth = () => {
    linked = null
    if (!mobile.matches && current.page === 'goals') open = true
  }
  let mine = false,
    owner = null,
    soloFold = false,
    linked = null,
    press = null,
    suppress = null,
    railY = 0,
    treeY = 0,
    previousRoute,
    lastFocus
  const save = () => {
    try {
      localStorage.setItem(storeKey, JSON.stringify({ pin, hidden, wideNav, folded: [...folded] }))
    } catch {}
  }
  const layer = $('#goal-layer')
  const control = (cmd, text, label = '', cls = '', extra = '') =>
    `<button type="button" data-g="${cmd}" class="${cls}" ${label ? `title="${esc(label)}" aria-label="${esc(label)}"` : ''} ${extra}>${text}</button>`
  const tool = (cmd, i, label, pressed) =>
    control(cmd, icon(i), label, 'g-icon', pressed === undefined ? '' : `aria-pressed="${pressed}"`)
  const profiles = (labelled) =>
    control(
      'reset',
      labelled(icon('people'), '전체 에이전트'),
      '전체 에이전트',
      'g-all',
      `aria-pressed="${owner === null}"`,
    ) +
    names
      .map((n, a) =>
        control(
          'owner:' + a,
          labelled(portrait(a), n),
          owner === a ? n + ' 필터 해제' : n + ' 목표만 보기',
          'g-profile',
          `data-agent="${a}" aria-pressed="${owner === a}"`,
        ),
      )
      .join('')
  const mini = () => {
    const wide = wideNav && !mobile.matches
    const labelled = (art, name) => art + `<span>${name}</span>`
    const navButton = (k) => {
      const name = k === 'account' ? '김서연' : labels[k]
      return btn(
        'go:' + k,
        labelled(k === 'account' ? portrait(5) : icon(k), name),
        page === k ? 'active' : '',
        name,
      )
    }
    return `<div class="g-mini ${wide ? 'g-wide' : ''}"><div class="g-tools">${mobile.matches ? '' : control('width', labelled(icon(wide ? 'undock' : 'dock'), '메뉴 접기'), wide ? '메뉴 접기' : '메뉴 펼치기', 'g-resize', `aria-expanded="${wide}"`)}<nav>${['search', 'todo', 'scenario', 'feed', 'world', 'desk'].map(navButton).join('')}</nav><div class="g-faces">${!open ? control('open', labelled(icon('goal'), '목표 열기'), '목표 열기', 'g-reopen') : ''}${profiles(labelled)}</div></div><div class="g-end">${btn('quiet', labelled(icon('moon'), '방해 금지'), quiet ? 'active' : '', '방해 금지')}${['settings', 'nodes', 'account'].map(navButton).join('')}</div></div>`
  }
  const filtered = () => goals.filter((g) => (owner === null || owner === g.a) && (!mine || pending(g)))
  const group = (a, list) => {
    const shown = owner === a ? !soloFold : !folded.has(a)
    return `<section class="g-group" data-owner="${a}"><div class="g-grouphead">${control('fold:' + a, icon(shown ? 'down' : 'next'), names[a] + (shown ? ' 접기' : ' 펼치기'), 'g-fold', `aria-expanded="${shown}"`)}${btn('talk:' + a, `${portrait(a)}<b>${names[a]}</b><small>${list.length}</small>`, 'g-chat' + (page === 'talk' && agent === a ? ' active' : ''), names[a] + ' 대화')}</div>${shown ? `<div class="g-branch">${list.map((g) => `<div class="g-item${current.route === 'goal/' + g.id ? ' chosen' : ''}" data-goal="${g.id}">${control('show:' + g.id, `<span>${g.title}</span><small class="${pending(g) ? 'g-wait' : ''}">${goalStatus(g)}</small>`, '', 'g-row', `aria-label="${g.title} · ${goalStatus(g)}" aria-current="${current.route === 'goal/' + g.id ? 'page' : 'false'}" title="${g.title} · 길게 눌러 연결 강조"`)}${tool('link:' + g.id, 'solo', g.title + (linked === g.id ? ' · 솔로 해제' : ' · 솔로 · 연결된 목표와 결과물만 강조'), linked === g.id)}</div>`).join('')}</div>` : ''}</section>`
  }
  const tree = () => {
    const list = filtered()
    return `<div class="g-tree" aria-label="목표">${mobile.matches ? '<div class="goal-people">' + profiles((art) => art) + '</div>' : `<div class="g-head"><h2>목표</h2>${tool('pin', 'pin', pin ? '고정 해제' : '목표 고정', pin)}${tool('close', 'close', '목표 닫기')}</div>`}<div class="g-switch">${['전체', '내 결정'].map((s, i) => control('filter:' + i, `${s} <span>${goals.filter((g) => (owner === null || owner === g.a) && (!i || pending(g))).length}</span>`, '', '', `aria-pressed="${mine === !!i}"`)).join('')}</div>${owner === null ? '' : control('reset', icon('back') + '모든 에이전트', '모든 에이전트', 'g-reset')}<div class="g-list">${
      names
        .map((n, a) => {
          const rows = list.filter((g) => g.a === a)
          return rows.length ? group(a, rows) : ''
        })
        .join('') ||
      '<small class="g-empty">' + (owner === null ? '' : names[owner] + ' · ') + '결정 대기 없음</small>'
    }</div></div>`
  }
  function isAncestor(ancestor, id) {
    for (let p = goals[id]; p.parent != null; p = goals[p.parent]) if (p.parent === ancestor) return true
    return false
  }
  function relatives(id) {
    return goals.filter((g) => g.id === id || isAncestor(g.id, id) || isAncestor(id, g.id))
  }
  function clearMarks() {
    document.querySelectorAll('.g-lit').forEach((n) => n.classList.remove('g-lit'))
  }
  function connections(id) {
    const set = relatives(id),
      assets = [...new Set(set.flatMap((g) => g.files))]
    return `<h2>연결된 목표</h2>${set.map((g) => `<div class="g-connection ${g.id === id ? 'origin' : ''}">${portrait(g.a)}<span>${g.title}<small>${names[g.a]} · ${g.id === id ? '선택한 목표' : isAncestor(g.id, id) ? '상위 목표' : '하위 목표'}</small></span></div>`).join('')}<h3>연관 결과물</h3>${assets.map((i) => `<div class="g-step">${icon('desk')}${files[i].name}</div>`).join('')}`
  }
  function showLinks(id) {
    clearMarks()
    const set = relatives(id),
      assets = [...new Set(set.flatMap((g) => g.files))]
    for (const g of set)
      document
        .querySelectorAll(`[data-goal="${g.id}"], [data-agent="${g.a}"], [data-owner="${g.a}"] .g-chat`)
        .forEach((n) => n.classList.add('g-lit'))
    for (const i of assets)
      host
        .querySelectorAll(`[data-do="file:${i}"], [data-item="desk/${i}"]`)
        .forEach((n) => (n.closest('.inspector') || n).classList.add('g-lit'))
    return connections(id)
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
    detail.innerHTML = tool('dismiss', 'close', '솔로 해제') + showLinks(id)
    detail.scrollTop = 0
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
    treeBox.innerHTML = mini() + (open ? tree() : '')
    treeBox.querySelector('.g-mini').scrollTop = railY
    if (open) treeBox.querySelector('.g-list').scrollTop = treeY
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
    if (mobile.matches || m4) {
      host.style.paddingLeft = ''
      layer.innerHTML =
        mobile.matches && page === 'goals'
          ? '<section class="g-detail g-phone-preview" hidden></section>'
          : ''
      return
    }
    const width = (wideNav ? 180 : 72) + (open ? 220 : 0)
    host.style.paddingLeft = width + 'px'
    layer.style.setProperty('--g-width', width + 'px')
    layer.style.setProperty('--g-rail', wideNav ? '180px' : '72px')
    layer.innerHTML = `<div id="goal-board" role="complementary" aria-label="에이전트별 목표"></div><section class="g-detail" aria-label="솔로" hidden></section>`
    updateTree()
  }
  function dismiss() {
    if (linked !== null) linked = null
    else if (mobile.matches && ['goals', 'related'].includes(page)) return back()
    else return
    updateTree(lastFocus)
  }
  function close() {
    open = false
    hidden = !pin
    linked = null
    save()
    mount()
    layer.querySelector('.g-reopen')?.focus({ preventScroll: true })
  }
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
      wideNav = !wideNav
      save()
      mount()
      layer.querySelector('[data-g="width"]').focus({ preventScroll: true })
      return
    }
    if (k === 'open') {
      open = true
      hidden = false
      save()
      mount()
      layer.querySelector('.g-head button').focus({ preventScroll: true })
      return
    }
    if (k === 'close') return close()
    if (k === 'dismiss') return dismiss()
    if (k === 'pin') {
      pin = !pin
      hidden = false
      save()
    }
    if (k === 'fold') {
      if (owner === i) soloFold = !soloFold
      else {
        folded.has(i) ? folded.delete(i) : folded.add(i)
        save()
      }
    }
    if (k === 'filter' || k === 'owner' || k === 'reset') {
      if (k === 'filter') mine = !!i
      else {
        owner = k === 'reset' || owner === i ? null : i
        soloFold = false
      }
      linked = null
      treeY = 0
      if (!mobile.matches && !open) {
        open = true
        hidden = false
        save()
        mount()
      }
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
      const detail = layer.querySelector('.g-detail')
      if (detail) detail.scrollTop = prev.y
    }
  }
  document.addEventListener('pointerdown', (e) => {
    finish()
    suppress = null
    const b = e.target.closest('.g-item button')
    if (!b || e.button !== 0) return
    press = { btn: b, id: +b.closest('[data-goal]').dataset.goal, x: e.clientX, y: e.clientY, active: false }
    press.timer = setTimeout(() => {
      press.active = true
      press.y = layer.querySelector('.g-detail').scrollTop
      paintDetail()
    }, 360)
  })
  document.addEventListener('pointermove', (e) => {
    if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > 9) finish()
  })
  for (const event of ['pointerup', 'pointercancel', 'blur', 'pagehide'])
    window.addEventListener(event, finish)
  document.addEventListener('contextmenu', (e) => {
    if (e.target.closest('.g-item button')) e.preventDefault()
  })
  document.addEventListener('keydown', (e) => {
    if (m4 || (!mobile.matches && !open) || $('#share').open || e.isComposing) return
    if (e.key === 'Enter') suppress = null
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
        y: layer.querySelector('.g-detail').scrollTop,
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
