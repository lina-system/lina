const $ = (s) => document.querySelector(s),
  mobile = matchMedia('(max-width:900px)')
let page = 'desk',
  m4 = options.get('scope') === 'm4',
  // null is a setting that could not be read. ?notify=unknown and ?notify=refused show the two failures.
  notifyAll = options.get('notify') === 'unknown' ? null : true,
  notifyWhy = { unknown: '읽기 실패', refused: '이 설정은 등록된 기기에서만 바꿀 수 있어서 저장하지 않음. 기기 목록에서 이 기기를 확인해야 함' }[options.get('notify')] ?? '',
  noticeTimer,
  search = ''
function notify(s) {
  clearTimeout(noticeTimer)
  $('#notice').textContent = s
  noticeTimer = setTimeout(() => ($('#notice').textContent = ''), 1800)
}
const openTasks = () => tasks.filter((t) => !t.done && t.kind !== 'work').length
// `?update=1` shows what an open tab offers after a deploy. A notice covers it, and unsaved text holds the reload.
function offerUpdate() {
  if (!options.has('update')) return
  const offer = $('#update')
  offer.innerHTML = '새 버전' + btn('update', '새로고침')
  // A phone's lists end above it. A notice that covers it for a moment leaves them where they are.
  new ResizeObserver(() => {
    if (offer.offsetHeight) document.documentElement.style.setProperty('--offer-height', offer.offsetHeight + 'px')
  }).observe(offer)
}
function update() {
  if ($('#add input')?.value.trim()) return notify('저장하지 않은 글 있음')
  options.delete('update')
  location.search = options
}
function menu() {
  const top = m4
    ? ['search', 'todo', 'desk', 'feed']
    : ['search', 'todo', 'scenario', 'feed', 'world', 'desk']
  const link = (k) =>
    btn(
      'go:' + k,
      icon(k) +
        labels[k] +
        (k === 'todo' ? `<small>${openTasks()}</small>` : ''),
      page === k ? 'active' : '',
    )
  return `<div class="brand"><svg width="28" height="28" viewBox="0 0 28 28" fill="currentColor"><path d="M2 4a3 3 0 0 1 6 0v15h13a3 3 0 1 1 0 6H5q-3 0-3-3zM17 0q0 9 9 9-9 0-9 9 0-9-9-9 9 0 9-9"/></svg>LINA${mobile.matches ? modeButton() : ''}</div>
    <nav>${top.map(link).join('')}</nav>${pinnedTools().length ? `<h4>핀 고정</h4><nav>${pinnedTools().map(([t, i]) => btn('tool:' + i, icon('panel') + t.title)).join('')}</nav>` : ''}${mobile.matches && !m4 ? '' : `<h4>대화</h4><div class="rail">${agents.map(([name, topic, line, status], a) => btn('talk:' + a, `<span class="portrait">${portrait(a)}<i class="dot d${a}"></i></span><span class="grow"><span class="inline">${name}<small>${status}</small></span><small>${mobile.matches ? esc(messages[a].at(-1)?.text || line) : topic + '<br>' + esc(messages[a].at(-1)?.text || line)}</small></span>`, 'person ' + (page === 'talk' && agent === a ? 'active' : ''))).join('')}</div>`}
    <div class="base"><footer>${link('settings')}${link('nodes')}</footer>${profileButton(profileName, 'person user')}</div>`
}
// The notification switch and the scheme are set only in the profile menu. Its button shows the presence dot.
const profileName = '김서연'
function profileButton(label, cls = '') {
  return btn('profile', portrait(5) + label, cls, profileName + ' 프로필')
}
function profileRows(page = false) {
  const dark = document.documentElement.classList.contains('dark')
  const scheme = [
    ['light', '라이트'],
    ['dark', '다크'],
  ]
  return `<div class="pm-top">${btn('go:account', portrait(5) + `<strong>${profileName}</strong>` + icon('next'))}${page ? '' : btn('dismiss', icon('close'), 'square', '프로필 닫기')}</div>
    <button type="button" ${notifyAll === null ? 'disabled' : `role="switch" aria-checked="${notifyAll}"`} data-do="notifyAll"${notifyWhy ? ' aria-describedby="notifyWhy"' : ''}>${icon('bell')}모든 기기 알림${notifyAll === null ? '' : `<small>${notifyAll ? '켜짐' : '꺼짐'}</small>`}<i class="switch ${notifyAll === null ? 'unknown' : notifyAll ? 'on' : ''}"></i></button>
    ${notifyWhy ? `<div class="pm-why"><small id="notifyWhy" role="alert">${notifyWhy}</small>${notifyAll === null ? btn('notifyRetry', '다시 시도') : ''}</div>` : ''}
    <div class="pm-mode">${icon('nodes')}화면 모드<div role="group" aria-label="화면 모드">${scheme.map(([k, name]) => `<button type="button" data-do="theme:${k}" aria-pressed="${(k === 'dark') === dark}">${name}</button>`).join('')}</div></div>
    <button type="button" data-notices="open">${icon('bell')}알림${icon('next')}</button>
    ${page ? '' : '<h4>더 보기</h4>'}${(page ? ['settings'] : m4 ? ['settings', 'nodes'] : ['settings', 'nodes', 'scenario']).map((k) => btn('go:' + k, icon(k) + labels[k] + icon('next'))).join('')}`
}
function find() {
  return (
    [
      ...files.map((f) => [f.name, 'file:' + f.id]),
      ...tools.map((t, i) => [t.title, 'tool:' + i]),
      ...tasks.map((t, i) => [t.title, 'jump:' + i]),
      ...articles.map((a) => [a.title, 'article:' + a.id]),
      ...names.map((n, i) => [n, 'talk:' + i]),
    ]
      .filter(([s]) => s.toLowerCase().includes(search.toLowerCase()))
      .map(([s, k]) => btn(k, esc(s), 'row'))
      .join('') || '<p>검색 결과 없음</p>'
  )
}
const views = {
  search: () =>
    `<div class="page"><input id="search" placeholder="파일, 할 일, 기사, 대화" value="${esc(search)}"><div id="found">${find()}</div></div>`,
  settings: settingsView,
  nodes: nodesView,
  view: toolView,
  account: () => `<div class="page">${portrait(5)}<h2>김서연</h2><p>소유자</p></div>`,
  // A phone opens the profile menu as a page, like every other menu.
  profile: () => `<div class="page menuPage">${profileRows(true)}</div>`,
  notices: () => `<div class="page">${noticesView()}</div>`,
}
const common = {
  attach: (i) => chooseNote(files[i].name),
  assign: (i) => {
    if (goals[i]?.a === agent) oneShotGoals.set(composerKey(), goals[i])
    back()
  },
  unassign: () => oneShotGoals.delete(composerKey()),
  unreply: () => replyTargets.delete(conversationKey()),
  cite: () => composerAttachments().push('“' + agents[agent][2] + '”'),
  detach: (i) => composerAttachments().splice(i, 1),
  wait: () => (pinned = !pinned),
  jump: (i) => talk(tasks[i].a, +i),
  check: (i) => (tasks[i].done = tasks[i].done ? '' : '완료'),
  answer,
  expand: (i) => (expanded = expanded === +i ? -1 : +i),
  group: (i) => (grouped = !!+i),
  version: (n, i) => {
    compare = +n === files[i].versions.length - 1 ? null : +n
    opened &&= compare !== null
  },
  exitDiff: () => {
    compare = null
    opened = false
  },
  openVersion: () => (opened = true),
  compareNow: () => (opened = false),
  restore,
  pin: (i) => (files[i].pin = !files[i].pin),
  pinTool: (i) => (tools[i].pin = !tools[i].pin),
  sort: (k) => {
    order = sortKey === k ? -order : 1
    sortKey = k
  },
  calc: () => (calculator = !calculator),
  save: (i) => (articles[i].saved = !articles[i].saved),
  read: (i) => (articles[i].read = articles[i].read ? '' : '12/15'),
  mark: (i) => {
    const a = articles[i]
    a.mark = a.mark ? '' : selection && a.body.includes(selection) ? selection : a.body.split('\n')[0]
    selection = ''
  },
}

function modeButton() {
  if (options.get('scope') !== 'm4') return ''
  return btn('mode', `M4 출시 범위<i class="switch ${m4 ? 'on' : ''}"></i>`, 'mode')
}
function talk(a, i = null, how) {
  remember(+a)
  target = i
  pinned = false
  go('talk/' + a, {}, how)
}
function content(route) {
  const { page: p, id, sub, key } = route
  if (sub === 'comments') return comments(key)
  if (sub === 'share') {
    if (sharing?.key !== key) sharing = { ...item(key), route: key }
    return `<div class="page sharePage">${sheet(key)}</div>`
  }
  switch (p) {
    case 'menu':
      return `<div class="rootMenu">${m4 && depth && !under ? btn('back', icon('back') + '뒤로', 'menu-back') : ''}${menu()}</div>`
    case 'desk':
      return id == null ? desk() : `<div class="fileDetail">${inspector(files[id])}</div>`
    case 'world':
      return timeline(id)
    case 'feed':
      return feed(id)
    case 'original':
      return reader(articles[id], true)
    case 'scenario':
      return id === 'studio' ? studio() : scenarios(id)
    case 'talk': {
      if (besideChat.includes(sub)) return mobile.matches ? agentPage(id, sub) : conversation()
      if (sub === 'monitor') return monitorPage(id)
      const pick = route.pick || (['assign', 'attach'].includes(sub) ? sub : undefined)
      return pick ? `<div class="page">${references(pick)}</div>` : sub ? runChat(runs[sub]) : conversation()
    }
    case 'todo':
      return todo()
    default:
      return views[p](id)
  }
}
// The top-left slot holds one button: the menu on home, Back everywhere below it.
function phoneMenu() {
  return btn('go:menu', icon('menu'), 'square', '메뉴')
}
function screen(route) {
  if (!mobile.matches && ['menu', 'home'].includes(route.page)) return screen(parse('home'))
  if (route.page === 'home' || route.page === 'related') {
    page = route.page
    const list = page === 'home'
    const title = list ? '홈' : '연결 보기'
    return `<section class="workspace"><header>${list ? phoneMenu() : btn('back', icon('back'), 'square', '뒤로')}<h1 class="grow">${title}</h1></header>${coreNotice}<main><div class="${list ? 'phone-goals' : 'phone-links'}">${list ? goalSidebar.tree() : goalSidebar.connections(route.id)}</div></main></section>`
  }
  if (route.page === 'goal') {
    page = 'goal'
    return goalTalk.conversation(route.id)
  }
  if (route.page === 'report' || route.page === 'picture') {
    page = route.page
    return page === 'report' ? reportScreen(route) : pictureScreen(route)
  }
  const { page: p, id, sub, pick, key } = route
  const talkPick = pick || (['assign', 'attach'].includes(sub) ? sub : undefined)
  page = p
  if (p === 'talk') agent = id
  // A phone shows the agent's state as a page of its own; a desktop keeps the chat and stands the panel beside it.
  const state = p === 'talk' && besideChat.includes(sub),
    statePage = state && mobile.matches
  const large = id == null,
    title =
      sub === 'comments'
        ? '답글'
        : sub === 'share'
          ? '공유'
          : p === 'talk'
          ? { assign: '목표 지정', attach: '파일 추가', monitor: '반복 작업' }[talkPick || sub] || ((statePage && panelTitle(sub)) || names[id])
          : id === 'studio'
            ? '스튜디오'
            : large
              ? labels[p]
              : { world: '게시물', desk: '파일', feed: '읽기', original: '원문', scenario: '시나리오', view: '도구' }[p] || labels[p]
  const dock = sub === 'comments' ? replyForm(key) : p === 'talk' && !talkPick && !statePage && sub !== 'monitor' ? composer(route) : ''
  // Only the M4 menu is a root of its own; otherwise the phone menu is a page under home.
  const root = p === 'menu' && m4,
    showBack = mobile.matches || (!large && p !== 'talk') || (sub && !state) || pick
  // Settings and nodes draw their menu and their page, each with its own header.
  if (!mobile.matches && ['settings', 'nodes'].includes(p))
    return (m4 ? `<aside>${menu()}</aside>` : '') + `<section class="workspace set-workspace">${content(route)}</section>`
  return (
    (m4 && !mobile.matches && !root ? `<aside>${menu()}</aside>` : '') +
    `<section class="workspace">${root ? '' : p === 'view' && !mobile.matches ? toolBar(id) : `<header class="${large && p !== 'menu' ? 'large' : ''}">${showBack ? btn('back', icon('back'), 'square', '뒤로') : ''}${p === 'talk' && !statePage ? portrait(agent) : ''}<h1 class="grow">${title}</h1>${p === 'scenario' && large ? btn('studio', '스튜디오') : ''}${p === 'talk' && !sub ? panelButton(id) : ''}${mobile.matches ? '' : modeButton()}</header>`}${coreNotice}<main>${!root && large && mobile.matches && p !== 'menu' ? `<h2 class="big">${title}</h2>` : ''}${content(route)}</main>${dock}</section>` +
    (state && !statePage ? agentPanel(id, sub) : '')
  )
}
function copyLink(key) {
  const url = location.href.split('#')[0] + '#' + key
  const manual = () => window.prompt('링크 복사', url)
  if (navigator.clipboard) navigator.clipboard.writeText(url).then(() => notify('링크 복사됨'), manual)
  else manual()
}
function updateLayout() {
  document.documentElement.dataset.layout = mobile.matches ? 'phone' : 'desktop'
}

function setTheme(dark) {
  const root = document.documentElement
  root.classList.toggle('dark', dark)
  root.dataset.theme = dark ? 'dark' : 'light'
}
const talkBase = () => (besideChat.includes(current.sub) ? current.key : current.route)
const actions = {
  ...common,
  ...toolActions,
  go: (i) => go(i),
  goal: (i) => go('goal/' + i),
  reportSize: (k) => (reportSize = k),
  reportVersion: (n, i) => reportShown.set(+i, +n),
  picture: (i) => {
    pictureStep = { [current.at - 1]: 'back', [current.at + 1]: 'next' }[i] ?? ''
    movePicture(+i)
  },
  retryPicture: () => notify('그림을 찾을 수 없음'),
  back: () => back(),
  talk,
  mode: () => {
    m4 = !m4
    if (m4 && ['scenario', 'world'].includes(page)) go('todo')
  },
  notifyAll: () => {
    notifyAll = !notifyAll
    notifyWhy = ''
  },
  notifyRetry: () => {
    notifyAll = true
    notifyWhy = ''
  },
  undo: (step) => (undoing = step === 'ask'),
  period: (at) => (usagePeriod = +at),
  rule: () => {},
  flag: () => {},
  add: () => {},
  devicePush: () => (pushOn = !pushOn),
  theme: (scheme) => setTheme(scheme === 'dark'),
  file: (i) => go('desk/' + i),
  folder: (i) => (folder = folders[i]),
  useCSV: () => go('desk/3', { calculator: true }),
  article: (i) => go('feed/' + i),
  // The chat keeps its place while the panel opens beside it.
  panel: (a) => go('talk/' + a + '/state', { scroll: capture().scroll }),
  pauseRoutine: (i) => (routines[i].on = !routines[i].on),
  attachList: () => go(talkBase() + '/attach'),
  assignList: () => go(talkBase() + '/assign'),
  comment: (key) => go(key + '/comments'),
  like: (key) => (thread(key).like = !thread(key).like),
  more: (key) => (more = key === more ? '' : key),
  copy: copyLink,
  store: (key) => {
    saved.add(key)
    notify('데스크에 저장됨')
  },
  todoLink: (key) => {
    const x = item(key)
    tasks.push({ kind: 'todo', title: x.title, note: x.line, a: x.a, link: key })
    notify('할 일에 추가됨')
  },
  sendCard: (a) => shareWith(+a),
  returnTo: (i) => {
    const x = cards[i]
    go(x.route, x)
  },
  studio: () => {
    draft = null
    go('scenario/studio')
  },
  duplicate: (i) => {
    newDraft(recipes[i].name + ' 복사본', recipes[i])
    go('scenario/studio')
  },
  review: (i) => {
    recipes[i].review = true
    notify('리뷰 요청됨')
  },
  choose: () => {
    picker = !picker
    repeatRun = false
  },
  repeat: () => {
    repeatRun = !repeatRun
    picker = repeatRun
  },
  execute: (a) => startRun(+a),
  style: (i) => (studioMode = +i),
  test: () => (draft.result = sample(draft)),
  publish,
}
function popoverPosition(anchor, size, width, height) {
  const left = Math.min(width - size.width - 12, Math.max(12, (anchor.left + anchor.right - size.width) / 2))
  const below = anchor.bottom + 8
  const limit = height - size.height - 12
  const top = below <= limit ? below : Math.max(12, Math.min(limit, anchor.top - size.height - 8))
  return { left, top }
}
function positionShare() {
  const dialog = $('#share')
  if (!dialog.open) return
  dialog.style.removeProperty('left')
  dialog.style.removeProperty('top')
  if (mobile.matches) return
  const trigger = host.querySelector(`[data-do="share:${sharing.key}"]`)
  if (!trigger) return dialog.close()
  const { left, top } = popoverPosition(
    trigger.getBoundingClientRect(),
    dialog.getBoundingClientRect(),
    innerWidth,
    innerHeight,
  )
  dialog.style.left = left + 'px'
  dialog.style.top = top + 'px'
}
window.addEventListener('resize', positionShare)
const profileMenu = $('#profile-menu')
function positionProfile() {
  const opener = document.querySelector('[data-do="profile"]')
  if (!profileMenu.open || !opener) return
  const at = opener.getBoundingClientRect(),
    above = at.top - profileMenu.offsetHeight - 8
  profileMenu.style.left = Math.max(10, Math.min(at.left, innerWidth - profileMenu.offsetWidth - 10)) + 'px'
  profileMenu.style.top =
    Math.max(10, Math.min(innerHeight - profileMenu.offsetHeight - 10, above > 8 ? above : at.bottom + 8)) + 'px'
}
window.addEventListener('resize', positionProfile)
document.addEventListener('click', (e) => {
  const dialog = $('#share')
  const outside = [dialog, profileMenu].find((box) => e.target === box)
  if (outside) {
    const rect = outside.getBoundingClientRect()
    if (e.clientX < rect.left || e.clientX > rect.right || e.clientY < rect.top || e.clientY > rect.bottom)
      outside.close()
    return
  }
  const command = e.target.closest('[data-do]')?.dataset.do
  if (!command) return
  const [k, i, j] = command.split(':')
  if (k === 'share') {
    sharing = reference(i)
    if (mobile.matches) return go(i + '/share')
    dialog.innerHTML = sheet(i)
    dialog.showModal()
    positionShare()
    return
  }
  if (k === 'profile') {
    if (mobile.matches) return go('profile')
    profileMenu.innerHTML = profileRows()
    profileMenu.showModal()
    positionProfile()
    return
  }
  if (dialog.open) dialog.close()
  if (profileMenu.open && !['notifyAll', 'notifyRetry', 'theme'].includes(k)) profileMenu.close()
  if (k === 'dismiss') return
  if (k === 'note') return $('#note' + i).focus()
  if (k === 'replyTo') {
    replyTargets.set(conversationKey(), e.target.closest('.turn').querySelector('p').textContent.split('\n')[0])
    refresh()
    return host.querySelector('textarea').focus({ preventScroll: true })
  }
  if (k === 'mention') {
    const input = $('#comment input')
    input.value =
      input.value.replace(/@[^\s@]*$/, '').trimEnd() +
      (input.value.replace(/@[^\s@]*$/, '').trim() ? ' ' : '') +
      '@' +
      names[i] +
      ' '
    input.dispatchEvent(new Event('input', { bubbles: true }))
    input.focus()
    return
  }
  if (k === 'update') return update()
  const before = current
  actions[k](i, j)
  if (current.sub === 'share' && ['copy', 'store', 'todoLink'].includes(k)) return back()
  if (before === current && !['back', 'attach', 'assign'].includes(k)) refresh()
  if (profileMenu.open) {
    profileMenu.innerHTML = profileRows()
    positionProfile()
  }
  if (['choose', 'repeat'].includes(k)) $('.recipe .faces')?.scrollIntoView({ block: 'nearest' })
  if (k === 'test') $('#trial').scrollIntoView({ block: 'nearest' })
})
document.addEventListener('selectionchange', () => {
  const s = getSelection()
  if (s.anchorNode?.parentElement?.closest('.bodycopy') && s.toString().trim())
    selection = s.toString().trim()
})
document.addEventListener('change', ({ target: t }) => {
  if (t.dataset.change === 'folder') {
    folder = t.value
    refresh()
  }
})
document.addEventListener('input', ({ target: t }) => {
  if (t.id === 'search') {
    search = t.value
    $('#found').innerHTML = find()
  }
  if (t.id === 'recipeSearch') {
    query = t.value
    $('#gallery').innerHTML = gallery()
  }
  if (t.dataset.tool) tools[tool].draft[t.dataset.tool] = t.value
  if ('toolSeek' in t.dataset) seekTool(+t.value)
  if (t.dataset.note) articles[t.dataset.note].note = t.value
  if (t.dataset.step != null) {
    if (t.dataset.step === 'time') draft.time = t.value
    else draft.steps[t.dataset.step] = t.value
    draft.result = ''
    $('#trial').innerHTML = ''
    const log = $('.studioLog')
    if (log) log.innerHTML = studioLog(draft)
  }
  if (t.name === 'msg') drafts[composerKey()] = t.value
  if (t.name === 'text') {
    thread(current.key).draft = t.value
    $('.hints').innerHTML = hints(t.value)
  }
  if (t.form?.id === 'cost') {
    const [base, tax, out] = t.form.elements
    out.value = won(Math.round(+base.value * (1 + tax.value / 100)))
  }
})
function send(text) {
  const run = runs[current.sub],
    log = run?.log || messages[agent]
  remember(agent)
  const key = composerKey()
  const chosen = oneShotGoals.get(key)
  if (chosen && chosen.a !== agent) return
  replyTargets.delete(key)
  const body = [...composerAttachments().splice(0), text].join('\n')
  if (chosen) {
    goalTalk.append(chosen, body)
    log.push({ text: body, goal: chosen.id })
    oneShotGoals.delete(key)
    drafts[key] = ''
    return
  }
  log.push({ text: body })
  drafts[key] = ''
  if (run) {
    const matches = articles.filter((a) => text.includes(a.topic) || text.includes(a.topic.split(' ')[0]))
    log.push({
      incoming: true,
      text: run.ask && matches.length ? matches.map((a) => a.title).join('\n') : sample(recipes[run.recipe]),
    })
    run.ask = false
  } else {
    const ref = cards[log.findLast((m) => m.card != null)?.card]
    if (ref)
      log.push({
        incoming: true,
        text:
          ref.key === 'feed/0'
            ? '첫 테이크는 창가에서, 두 번째는 책장 앞에서 녹음해요. 두 파일의 음량을 맞춰 비교할게요.'
            : `「${ref.title}」에서 이어 볼게요. ${ref.answer}`,
      })
  }
}
document.addEventListener('submit', (e) => {
  e.preventDefault()
  const f = e.target,
    d = Object.fromEntries(new FormData(f))
  if (f.id === 'tool-add') addToTool(d)
  if (f.id === 'goal-send') return goalTalk.post(d.goalText)
  if (f.id === 'add' && d.title.trim())
    tasks.push({ kind: 'todo', title: d.title.trim(), a: +d.agent, note: '직접 추가' })
  if (f.id === 'idea' && d.idea.trim()) newDraft(d.idea.trim())
  if (f.id === 'revise' && d.edit.trim()) revise(d.edit.trim())
  if (f.id === 'send' && d.msg.trim()) send(d.msg)
  if (f.id === 'comment' && d.text.trim()) reply(f.dataset.key, d.text.trim())
  refresh()
  if (['send', 'comment'].includes(f.id)) $('main').scrollTop = $('main').scrollHeight
  if (['idea', 'revise'].includes(f.id)) {
    $('#revise input')?.focus({ preventScroll: true })
    $('#revise')?.scrollIntoView({ block: 'nearest' })
  }
  if (['add', 'tool-add'].includes(f.id)) $(`#${f.id} input`).focus()
})
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && besideChat.includes(current.sub) && !e.isComposing && !$('#share').open && !profileMenu.open) return back()
  if (e.key === 'Enter' && !e.isComposing && !e.shiftKey && ['msg', 'goalText'].includes(e.target.name)) {
    e.preventDefault()
    e.target.form.requestSubmit()
  }
})
