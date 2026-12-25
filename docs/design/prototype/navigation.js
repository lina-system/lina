const host = $('#app'),
  stack = [],
  scrollAreas = ['main', '.agent-state', '.daily .reader', '.rail', '.digest', '.pins', '.scrollX', '.hints', '.faces']
let current,
  shownKey = null, // the conversation on screen
  depth = 0,
  drag = null,
  under = null
const lastKey = 'lina.demo.lastTalk'
views.compose = compose
// A desktop opens on the conversation last seen, the first agent's at first.
function lastTalk() {
  try {
    const a = Number(localStorage.getItem(lastKey))
    return agents[a] ? a : 0
  } catch {
    return 0
  }
}
function parse(route) {
  let [p, n, sub, pick] = route.split('/')
  // The goal list is home on both layouts. A phone shows it as its first page; a desktop keeps it beside the body.
  if (p === 'goals') p = 'home'
  if (!mobile.matches && ['home', 'menu'].includes(p)) return parse('talk/' + lastTalk())
  if (p === 'compose') return { page: p, id: 'new', key: p, route: p }
  if (p === 'home') return m4 ? parse('menu') : { page: p, key: p, route: p }
  if (['goal', 'related'].includes(p) && /^\d+$/.test(n) && goals[+n])
    return { page: p, id: +n, key: `${p}/${+n}`, route: `${p}/${+n}` }
  if (p === 'report' && /^\d+$/.test(n) && reports[+n]) return { page: p, id: +n, key: `${p}/${+n}`, route: `${p}/${+n}` }
  if (p === 'picture' && /^\d+$/.test(n) && pictureRuns[+n]) {
    const at = pictureRuns[+n].files[sub] ? +sub : 0
    return { page: p, id: +n, at, key: `${p}/${+n}`, route: `${p}/${+n}/${at}` }
  }
  const pages = { settings: { ...settingPages, ...pairPages }, nodes: nodePages, pair: enterPages, view: tools }[p]
  if (pages && Object.keys(pages).includes(n)) return { page: p, id: n, key: `${p}/${n}`, route: `${p}/${n}` }
  if (!Object.hasOwn(labels, p) && !['menu', 'original'].includes(p))
    return parse(mobile.matches ? (m4 ? 'menu' : 'home') : 'talk/' + lastTalk())
  if (p === 'scenario' && n === 'studio') return { route: 'scenario/studio', page: p, id: n }
  const values = p === 'talk' ? agents : p === 'original' ? articles : collections[p]
  const id = values && /^\d+$/.test(n) && values[+n] ? +n : p === 'talk' ? 0 : undefined
  if (p === 'original' && id == null) return parse('feed')
  const isRun = p === 'talk' && id != null && /^\d+$/.test(sub) && runs[sub]?.a === id
  if (
    id == null ||
    !(
      (collections[p] && ['comments', 'share'].includes(sub)) ||
      (p === 'talk' &&
        (['assign', 'attach', ...besideChat].includes(sub) || isRun || (sub === 'monitor' && monitors.some((m) => m.a === id))))
    )
  )
    sub = undefined
  if (!(isRun && ['assign', 'attach'].includes(pick))) pick = undefined
  const key = id == null ? p : p + '/' + id
  const base = sub ? key + '/' + sub : key
  return { page: p, id, key, sub, pick, route: pick ? base + '/' + pick : base }
}
function capture() {
  if (shownKey) readingPlace.save(shownKey, host.querySelector('main'))
  const scroll = {}
  for (const s of scrollAreas) {
    const el = host.querySelector(s)
    if (el) scroll[s] = [el.scrollLeft, el.scrollTop]
  }
  return { scroll, compare, opened, calculator, more, picker, repeatRun }
}
function reference(key) {
  return { ...item(key), ...capture(), route: current.page === 'world' ? current.route : key }
}
// A conversation returns to its own reading place, not to the offset its visit had.
function placeScroll(root, key, scroll = {}) {
  for (const [s, [x, y]] of Object.entries(scroll)) root.querySelector(s)?.scrollTo(x, y)
  if (key) readingPlace.restore(key, root.querySelector('main'))
}
function draw(route, state = {}) {
  const key = conversationKey(route),
    redrawn = route === current && key === shownKey
  current = route
  shownKey = key
  compare = state.compare ?? null
  opened = !!state.opened
  calculator = !!state.calculator
  more = state.more || ''
  picker = !!state.picker
  repeatRun = !!state.repeatRun
  host.innerHTML = screen(route)
  if (page === 'talk')
    try {
      localStorage.setItem(lastKey, agent)
    } catch {}
  goalSidebar.mount()
  document.title = 'LINA · ' + ($('h1')?.textContent || '메뉴')
  placeScroll(host, key, state.scroll)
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
  // Going up to a chat already in history redraws the page being left first; the target waits for the chat.
  if (target != null && page === 'talk') {
    const el = $('#task' + target)
    el?.scrollIntoView({ block: 'center' })
    el?.classList.add('highlight')
    target = null
  } else if (redrawn) main.scrollTop = state.scroll.main[1]
  else if (!state.scroll?.main && route.sub === 'comments') main.scrollTop = main.scrollHeight
  pictureFocus(route)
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
// Pages enter from the right. The menu enters from the left, the side of the button and the desktop menu.
function animate(backwards, left = false) {
  const old = ghost(),
    oldScroll = capture().scroll
  old.append(...host.childNodes)
  for (const [s, [x, y]] of Object.entries(oldScroll)) old.querySelector(s)?.scrollTo(x, y)
  old.querySelectorAll('[id]').forEach((e) => e.removeAttribute('id'))
  old.style.zIndex = backwards ? 2 : 0
  translate(host, left ? (backwards ? 0 : -100) : backwards ? -30 : 100)
  host.style.transition = 'none'
  return () => {
    void host.offsetWidth
    host.style.transition = ''
    translate(host, 0)
    translate(old, left ? (backwards ? -100 : 0) : backwards ? 100 : -30)
    setTimeout(() => old.remove(), 275)
  }
}
function transition(route, state, backwards = false, still = false) {
  const left = backwards ? current.page === 'menu' && route.page === 'home' : route.page === 'menu' && !m4
  const finish = mobile.matches && !under && !still ? animate(backwards, left) : null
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
// On a phone, conversations, goals and the menu sit under home; the menu's destinations sit under the menu.
const listed = ['home', 'menu', 'talk', 'goal', 'related', 'report', 'picture', 'pair']
function ancestors(route) {
  const up = []
  const root = mobile.matches ? (m4 ? 'menu' : 'home') : null
  if (root && route.page !== root) up.push(root)
  if (root === 'home' && !listed.includes(route.page)) up.push('menu')
  // A report and a run's pictures sit under the conversation of the agent that made them.
  if (route.page === 'report' || route.page === 'picture')
    up.push('talk/' + (route.page === 'report' ? reports : pictureRuns)[route.id].a)
  if (['profile', 'notices'].includes(route.page)) up.push('me')
  if (route.page === 'original') up.push('feed/' + route.id)
  else if (route.page === 'compose') up.push('feed')
  else if (route.page === 'view') up.push('desk')
  else if (route.id != null && !listed.includes(route.page)) up.push(route.page)
  if (route.sub) up.push(route.key)
  if (besideChat.indexOf(route.sub) > 0) up.push(route.key + '/state')
  if (/^note\d/.test(route.sub)) up.push(route.key + '/notebook')
  if (route.pick) up.push(route.key + '/' + route.sub)
  return up
}
const parentOf = (route) => ancestors(route).at(-1) ?? null
function go(path, state = {}, { replace = false } = {}) {
  const route = parse(path)
  if (current.route === route.route) return
  const prev = capture()
  stack[depth] = { route: current, ...prev }
  const up = stack.slice(0, depth).findLastIndex((s) => s.route.route === route.route)
  if (up >= 0) {
    stack[up] = { ...stack[up], ...state, route: stack[up].route }
    return history.go(up - depth)
  }
  const sibling = replace || parentOf(current) === parentOf(route)
  if (sibling) history.replaceState({ depth }, '', '#' + route.route)
  else {
    stack.length = ++depth
    history.pushState({ depth }, '', '#' + route.route)
  }
  stack[depth] = { route }
  state.scroll = {
    '.rail': prev.scroll['.rail'] || [0, 0],
    ...(page === 'feed' && route.page === 'feed' ? { '.digest': prev.scroll['.digest'] || [0, 0] } : {}),
    // The chat keeps its place while the panel beside it changes.
    ...(!mobile.matches && route.key === current.key && besideChat.includes(route.sub) ? { main: prev.scroll.main } : {}),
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
  const route = parse(location.hash.slice(1))
  if (history.state?.depth === depth && current.route === route.route) return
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
  offerUpdate()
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
  opened = !!prev.opened
  calculator = !!prev.calculator
  more = prev.more || ''
  picker = !!prev.picker
  repeatRun = !!prev.repeatRun
  under.innerHTML = screen(prev.route)
  page = current.page
  agent = oldAgent
  ;({ compare, opened, calculator, more, picker, repeatRun } = now)
  under.querySelectorAll('[id]').forEach((el) => el.removeAttribute('id'))
  placeScroll(under, conversationKey(prev.route), prev.scroll)
  if (under.querySelector('main').scrollTop > 48)
    under.querySelector('header')?.style.setProperty('--small', 1)
  host.style.transition = 'none'
}
function previewMenu() {
  const was = { page, agent }
  under = ghost()
  under.style.transition = 'none'
  under.style.zIndex = 2
  translate(under, -100)
  under.innerHTML = screen(parse('menu'))
  ;({ page, agent } = was)
  under.querySelectorAll('[id]').forEach((el) => el.removeAttribute('id'))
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
// The left edge follows the top-left button: on home it pulls the menu in, below home it goes one level back.
// The menu itself closes by a leftward swipe anywhere on it.
function dragMode(e) {
  const below = depth && stack[depth - 1]
  if (current.page === 'menu' && !m4) return below ? 'close' : null
  if (e.clientX > 32) return null
  if (current.page === 'home') return 'open'
  return below ? 'back' : null
}
host.addEventListener('pointerdown', (e) => {
  if (!mobile.matches || under || !e.isPrimary || e.button !== 0) return
  const mode = dragMode(e)
  if (mode) drag = { mode, x: e.clientX, y: e.clientY, t: e.timeStamp, last: e.clientX, v: 0, dx: 0 }
})
host.addEventListener('pointermove', (e) => {
  if (!drag) return
  const sign = drag.mode === 'close' ? -1 : 1,
    dx = Math.max(0, sign * (e.clientX - drag.x))
  if (!under) {
    if (Math.abs(e.clientY - drag.y) > Math.max(dx, 7)) {
      drag = null
      return
    }
    if (dx < 5) return
    if (e.isTrusted) host.setPointerCapture(e.pointerId)
    if (drag.mode === 'open') previewMenu()
    else {
      previewBack()
      if (drag.mode === 'close') translate(under, 0)
    }
  }
  const dt = e.timeStamp - drag.t
  if (dt >= 8 || (!drag.dx && dt > 0)) {
    drag.v = (sign * (e.clientX - drag.last)) / dt
    drag.last = e.clientX
    drag.t = e.timeStamp
  }
  drag.dx = dx
  const p = (100 * dx) / host.clientWidth
  if (drag.mode === 'open') translate(under, p - 100)
  else if (drag.mode === 'close') translate(host, -p)
  else {
    translate(host, p)
    translate(under, -30 + 0.3 * p)
  }
})
function endDrag(e) {
  if (!drag) return
  const done =
    under &&
    e.type === 'pointerup' &&
    shouldReturn(drag.dx, host.clientWidth, e.timeStamp - drag.t < 100 ? drag.v : 0)
  const { mode } = drag
  drag = null
  if (!under) return
  host.style.transition = ''
  under.style.transition = ''
  if (mode === 'open') translate(under, done ? 0 : -100)
  else if (mode === 'close') translate(host, done ? -100 : 0)
  else {
    translate(host, done ? 100 : 0)
    translate(under, done ? 0 : -30)
  }
  const old = under
  setTimeout(() => {
    if (old !== under) return
    if (done && mode === 'open') go('menu')
    else if (done) history.back()
    else {
      under.remove()
      under = null
    }
  }, 265)
}
host.addEventListener('pointerup', endDrag)
host.addEventListener('pointercancel', endDrag)
boot()
