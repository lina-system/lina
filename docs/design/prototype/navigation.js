const host = $('#app'),
  stack = [],
  scrollAreas = ['main', '.daily .reader', '.rail', '.digest', '.pins', '.scrollX', '.hints', '.faces']
let current,
  depth = 0,
  drag = null,
  under = null,
  rootPending = false
function parse(route) {
  let [p, n, sub, pick] = route.split('/')
  if (p === 'goals') return { page: p, key: p, route: p }
  if (['goal', 'related'].includes(p) && /^\d+$/.test(n) && goals[+n])
    return { page: p, id: +n, key: `${p}/${+n}`, route: `${p}/${+n}` }
  const pages = { settings: settingPages, nodes: machines }[p]
  if (pages && Object.keys(pages).includes(n)) return { page: p, id: n, key: `${p}/${n}`, route: `${p}/${n}` }
  const fallback = mobile.matches ? 'menu' : 'desk'
  if (!Object.hasOwn(labels, p) && !['menu', 'original'].includes(p)) p = fallback
  if (p === 'scenario' && n === 'studio') return { route: 'scenario/studio', page: p, id: n }
  const values = p === 'talk' ? agents : p === 'original' ? articles : collections[p]
  const id = values && /^\d+$/.test(n) && values[+n] ? +n : p === 'talk' ? 0 : undefined
  if (p === 'original' && id == null) return parse('feed')
  const isRun = p === 'talk' && id != null && /^\d+$/.test(sub) && runs[sub]?.a === id
  if (
    id == null ||
    !(
      (collections[p] && ['comments', 'share'].includes(sub)) ||
      (p === 'talk' && (['assign', 'attach'].includes(sub) || isRun))
    )
  )
    sub = undefined
  if (!(isRun && ['assign', 'attach'].includes(pick))) pick = undefined
  const key = id == null ? p : p + '/' + id
  const base = sub ? key + '/' + sub : key
  return { page: p, id, key, sub, pick, route: pick ? base + '/' + pick : base }
}
function capture() {
  const scroll = {}
  for (const s of scrollAreas) {
    const el = host.querySelector(s)
    if (el) scroll[s] = [el.scrollLeft, el.scrollTop]
  }
  return { scroll, compare, calculator, more, picker, repeatRun }
}
function reference(key) {
  return { ...item(key), ...capture(), route: current.page === 'world' ? current.route : key }
}
function draw(route, state = {}) {
  current = route
  compare = state.compare ?? null
  calculator = !!state.calculator
  more = state.more || ''
  picker = !!state.picker
  repeatRun = !!state.repeatRun
  host.innerHTML = screen(route)
  goalSidebar.mount()
  document.title = 'LINA · ' + ($('h1')?.textContent || '메뉴')
  for (const [s, [x, y]] of Object.entries(state.scroll || {})) host.querySelector(s)?.scrollTo(x, y)
  const main = $('main'),
    bar = $('header.large'),
    big = $('.big')
  if (bar && big) {
    const shrink = () => {
      const v = Math.min(1, Math.max(0, main.scrollTop / 48))
      bar.style.setProperty('--small', v)
      big.style.transform = `scale(${1 - v * 0.28})`
      big.style.opacity = 1 - v
    }
    main.onscroll = shrink
    shrink()
  }
  if (target != null) {
    const el = $('#task' + target)
    el?.scrollIntoView({ block: 'center' })
    el?.classList.add('highlight')
    target = null
  } else if (
    !state.scroll?.main &&
    (route.sub === 'comments' || (page === 'talk' && !route.sub && messages[agent].length))
  )
    main.scrollTop = main.scrollHeight
  if (route.page === 'goal' && !state.scroll?.main) goalTalk.restore(route.id, main)
  if (state.title) {
    const anchor = host
      .querySelector(`[data-item="${state.key}"]`)
      ?.closest('.post,.reader,.inspector,.recipe')
    anchor?.classList.add('returned')
  }
}
function refresh() {
  draw(current, capture())
}
function translate(el, n) {
  el.style.transform = `translate3d(${n}%,0,0)`
}
function ghost() {
  const el = document.createElement('div')
  el.className = 'layer'
  el.inert = true
  el.setAttribute('aria-hidden', 'true')
  host.after(el)
  return el
}
function animate(backwards) {
  const old = ghost(),
    oldScroll = capture().scroll
  old.append(...host.childNodes)
  for (const [s, [x, y]] of Object.entries(oldScroll)) old.querySelector(s)?.scrollTo(x, y)
  old.querySelectorAll('[id]').forEach((e) => e.removeAttribute('id'))
  old.style.zIndex = backwards ? 2 : 0
  translate(host, backwards ? -30 : 100)
  host.style.transition = 'none'
  return () => {
    void host.offsetWidth
    host.style.transition = ''
    translate(host, 0)
    translate(old, backwards ? 100 : -30)
    setTimeout(() => old.remove(), 275)
  }
}
function transition(route, state, backwards = false, still = false) {
  const finish = mobile.matches && !under && !still ? animate(backwards) : null
  draw(route, state)
  finish?.()
  if (under) {
    under.remove()
    under = null
    host.style.transition = 'none'
    translate(host, 0)
    void host.offsetWidth
    host.style.transition = ''
  }
}
// History holds the way up, not the visit order. A page's ancestors sit below it, a sibling replaces it.
function ancestors(route) {
  const up = []
  if (mobile.matches && route.page !== 'menu') up.push('menu')
  if (route.page === 'goal') up.push(mobile.matches ? 'goals' : 'talk/' + goals[route.id].a)
  else if (route.page === 'related') up.push('goals')
  else if (route.page === 'original') up.push('feed/' + route.id)
  else if (route.id != null && route.page !== 'talk') up.push(route.page)
  if (route.sub) up.push(route.key)
  if (route.pick) up.push(route.key + '/' + route.sub)
  return up
}
function level(route) {
  if (route.page === 'menu' || route.sub) return null
  if (route.page === 'goal') return mobile.matches ? 'goal' : 'top'
  if (route.id == null || route.page === 'talk') return 'top'
  return route.page
}
function go(path, state = {}, { replace = false } = {}) {
  const route = parse(path)
  if (current.route === route.route) return
  const prev = capture()
  if (current.page === 'goal') goalTalk.rememberPosition(current.id, $('main'))
  stack[depth] = { route: current, ...prev }
  const up = stack.slice(0, depth).findLastIndex((s) => s.route.route === route.route)
  if (up >= 0) {
    stack[up] = { ...stack[up], ...state, route: stack[up].route }
    return history.go(up - depth)
  }
  if (route.page === 'menu' && depth) {
    rootPending = true
    return history.go(-depth)
  }
  // The goal list holds agents and goals, so opening one from it goes a level down.
  const sibling =
    replace || route.page === 'menu' || (current.page !== 'goals' && level(current) !== null && level(current) === level(route))
  if (sibling) history.replaceState({ depth }, '', '#' + route.route)
  else {
    stack.length = ++depth
    history.pushState({ depth }, '', '#' + route.route)
  }
  stack[depth] = { route }
  state.scroll = {
    '.rail': prev.scroll['.rail'] || [0, 0],
    ...(page === 'feed' && route.page === 'feed' ? { '.digest': prev.scroll['.digest'] || [0, 0] } : {}),
    ...state.scroll,
  }
  transition(route, state, false, sibling)
}
function back() {
  if (depth) return history.back()
  const up = ancestors(current).at(-1)
  if (up) go(up, {}, { replace: true })
}
function sync() {
  let route = parse(location.hash.slice(1))
  if (rootPending && (history.state?.depth ?? 0) === 0) {
    rootPending = false
    history.replaceState({ depth: 0 }, '', '#menu')
    route = parse('menu')
    stack[0] = { route }
  }
  if (history.state?.depth === depth && current.route === route.route) return
  if (current.page === 'goal') goalTalk.rememberPosition(current.id, $('main'))
  drag = null
  $('#share').close()
  stack[depth] = { route: current, ...capture() }
  const next = history.state?.depth ?? depth + 1,
    prev = next < depth
  depth = next
  if (!history.state) history.replaceState({ depth }, '', '#' + route.route)
  transition(route, stack[depth]?.route.route === route.route ? stack[depth] : {}, prev)
}
function boot() {
  updateLayout()
  const viewport = window.visualViewport
  const fit = () => {
    if (!viewport) return
    const reduced = mobile.matches && viewport.scale === 1
    host.style.height = reduced ? viewport.height + 'px' : ''
    host.style.top = reduced ? viewport.offsetTop + 'px' : ''
  }
  viewport?.addEventListener('resize', fit)
  viewport?.addEventListener('scroll', fit)
  fit()
  setTheme(false)
  const route = parse(location.hash.slice(1))
  for (const path of [...ancestors(route), route.route]) {
    depth = stack.length
    history[depth ? 'pushState' : 'replaceState']({ depth }, '', '#' + path)
    stack.push({ route: parse(path) })
  }
  draw(route)
  window.addEventListener('popstate', sync)
  window.addEventListener('hashchange', sync)
  matchMedia('(max-width:1120px)').addEventListener('change', refresh)
  mobile.addEventListener('change', () => {
    updateLayout()
    fit()
    goalSidebar.changeWidth()
    refresh()
  })
}
function previewBack() {
  const prev = stack[depth - 1],
    oldAgent = agent
  under = ghost()
  under.style.transition = 'none'
  translate(under, -30)
  const now = capture()
  compare = prev.compare ?? null
  calculator = !!prev.calculator
  more = prev.more || ''
  picker = !!prev.picker
  repeatRun = !!prev.repeatRun
  under.innerHTML = screen(prev.route)
  page = current.page
  agent = oldAgent
  ;({ compare, calculator, more, picker, repeatRun } = now)
  under.querySelectorAll('[id]').forEach((el) => el.removeAttribute('id'))
  for (const [s, [x, y]] of Object.entries(prev.scroll || {})) under.querySelector(s)?.scrollTo(x, y)
  if (under.querySelector('main').scrollTop > 48)
    under.querySelector('header')?.style.setProperty('--small', 1)
  host.style.transition = 'none'
}
function shouldReturn(dx, width, vx) {
  return options.get('swipe') === 'half' ? dx >= width * 0.5 : dx >= width * 0.4 || vx > 0.45
}
host.addEventListener(
  'touchmove',
  (e) => {
    if (under && drag && e.cancelable) e.preventDefault()
  },
  { passive: false },
)
host.addEventListener('pointerdown', (e) => {
  if (
    !mobile.matches ||
    !depth ||
    !stack[depth - 1] ||
    under ||
    e.clientX > 32 ||
    !e.isPrimary ||
    e.button !== 0
  )
    return
  drag = { x: e.clientX, y: e.clientY, t: e.timeStamp, last: e.clientX, v: 0, dx: 0 }
})
host.addEventListener('pointermove', (e) => {
  if (!drag) return
  const dx = Math.max(0, e.clientX - drag.x)
  if (!under) {
    if (Math.abs(e.clientY - drag.y) > Math.max(dx, 7)) {
      drag = null
      return
    }
    if (dx < 5) return
    if (e.isTrusted) host.setPointerCapture(e.pointerId)
    previewBack()
  }
  const dt = e.timeStamp - drag.t
  if (dt >= 8 || (!drag.dx && dt > 0)) {
    drag.v = (e.clientX - drag.last) / dt
    drag.last = e.clientX
    drag.t = e.timeStamp
  }
  drag.dx = dx
  const p = (100 * dx) / host.clientWidth
  translate(host, p)
  translate(under, -30 + 0.3 * p)
})
function endDrag(e) {
  if (!drag) return
  const done =
    under &&
    e.type === 'pointerup' &&
    shouldReturn(drag.dx, host.clientWidth, e.timeStamp - drag.t < 100 ? drag.v : 0)
  drag = null
  if (!under) return
  host.style.transition = ''
  under.style.transition = ''
  translate(host, done ? 100 : 0)
  translate(under, done ? 0 : -30)
  const old = under
  setTimeout(() => {
    if (old !== under) return
    if (done) history.back()
    else {
      under.remove()
      under = null
    }
  }, 265)
}
host.addEventListener('pointerup', endDrag)
host.addEventListener('pointercancel', endDrag)
boot()
