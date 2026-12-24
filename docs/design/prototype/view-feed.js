Object.assign(paths, {
  write: 'M12 4H4v16h16v-8M9 15l.7-3.2L18.5 3 21 5.5l-8.8 8.8z',
  photo: 'M4 5h16v14H4zM4 16l5-5 4 4 3-3 4 4M15.5 9h.01',
})
let selection = '',
  feedView = 'timeline',
  written = { text: '', photo: '' }
const ownPosts = []
// The newest article already on screen at the previous visit.
const lastSeen = 2
const memoDrafts = new Map()
const openDays = new Set()
const reason = (a) => `<div class="reason">${by(a.a)}<small>${a.why}</small></div>`
const photo = (a) =>
  a.hero
    ? `<img width="800" height="533" class="hero" src="${demoAsset(a.hero.file)}" alt="${a.source} · 녹음 장비">`
    : ''
const controls = (a) =>
  btn('save:' + a.id, a.saved ? '저장 취소' : '저장') + btn('read:' + a.id, a.read ? '안 읽음' : '다 읽음')
function memo(a) {
  const draft = memoDrafts.get(a.id)
  if (draft == null)
    return a.note
      ? `<div class="comment">${portrait(5)}<div class="inline"><strong>${profileName}</strong><small>${a.noteTime}</small></div><p>${esc(a.note)}</p></div>`
      : ''
  return `<div class="memoEditor"><div>${btn('mark:' + a.id, a.mark ? '밑줄 해제' : '밑줄')}<button type="button" data-do="note:${a.id}" aria-pressed="true">메모</button></div>
    <div class="memoField"><textarea id="note${a.id}" data-memo-text="${a.id}" aria-label="메모">${esc(draft)}</textarea><div class="memoEnd"><button type="button" class="primary" data-memo="save:${a.id}">저장</button><button type="button" data-memo="cancel:${a.id}">취소</button></div></div></div>`
}
function reader(a, original = false) {
  const lines = a.body.split('\n')
  // The memo belongs to the underlined passage, or to the opening paragraph before one is chosen.
  const noted = Math.max(0, a.mark ? lines.findIndex((p) => p.includes(a.mark)) : 0)
  const paragraphs = lines
    .map(
      (p, i) =>
        `<p>${a.mark ? esc(p).replace(esc(a.mark), `<mark>${esc(a.mark)}</mark>`) : esc(p)}</p>${!original && i === noted ? memo(a) : ''}`,
    )
    .join('')
  return `<article class="reader"><small>${a.source}</small><h2>${a.title}</h2><div class="byline"><strong>${a.author}</strong><small>${a.day} ${a.time} 게시</small><small>읽는 시간 ${a.min}분</small></div>${original ? '' : reason(a)}
  ${original ? `<small>${a.url}</small>` : `${bar(`feed/${a.id}`)}`}
  ${photo(a)}<div class="bodycopy">${paragraphs}</div>${original ? '' : `<div class="actions"><a href="#original/${a.id}" target="_blank">원문 열기 ↗</a></div><small>${a.url}</small>`}</article>`
}
const date = (day) => (day === '오늘' ? '12월 15일' : '12월 14일')
function feedPost(a, time, body) {
  return `<article class="post"><div class="strand ${a == null ? 'mine' : ''}">${portrait(a ?? 5)}<div>${author(a, time)}${body}</div></div></article>`
}
function sharedArticle(x, open) {
  const card = `${photo(x)}<strong>${x.title}</strong><small>${x.source} · ${date(x.day)} · ${x.time}</small>`
  return feedPost(x.a, x.time, `<p>${x.why}</p>${btn('article:' + x.id, card, 'shared ' + (open ? 'active' : ''))}`)
}
// The agents' posts and the articles they share take turns, each newest first.
function feedTimeline(list, open) {
  const own = ownPosts.map((p) =>
    feedPost(null, p.time, (p.text ? `<p>${esc(p.text)}</p>` : '') + (p.photo ? `<img src="${p.photo}" alt="사진">` : '')),
  )
  const shared = events.toReversed().flatMap((e, i) => [feedPost(e.a, e.time, `<p>${e.text}</p>`), sharedArticle(list[i], open === list[i])])
  return `<div class="digest stream">${[...own, ...shared].join('')}</div>`
}
function feedArticles(list, a) {
  const story = (x) =>
    (x.id === lastSeen ? '<div class="since">지난번 이후</div>' : '') +
    btn(
      'article:' + x.id,
      `<strong>${x.title}</strong><p>${x.body.split('\n')[0]}</p><span class="sourceLine">${x.source} · ${date(x.day)}${x.read ? ` · ${x.read} 읽음` : ''}${portrait(x.a)}</span>`,
      'story ' + (a === x ? 'active' : ''),
    )
  const days = ['오늘', '어제'].map((day) => {
    const items = list.filter((x) => x.day === day),
      rows = items.map(story).join(''),
      title = `<h3>${date(day)}</h3>`
    if (mobile.matches || day === '오늘') return `<section class="day"><div class="dayHead">${title}</div>${rows}</section>`
    return `<details class="day" data-day="${day}" ${openDays.has(day) || items.includes(a) ? 'open' : ''}><summary>${title}<small>${items.length}</small><span><b class="unfold">펼치기</b><b class="fold">접기</b>${icon('next')}</span></summary>${rows}</details>`
  })
  return `<div class="digest">${days.join('')}</div>`
}
function feed(id) {
  const list = articles.filter((a) => !a.hidden),
    a = list.find((x) => x.id === id)
  if (mobile.matches && a) return reader(a)
  const tab = (view, name) => `<button type="button" data-feed="${view}" aria-pressed="${feedView === view}">${name}</button>`
  return `${a || (feedView === 'articles' && !mobile.matches) ? '' : `<button type="button" class="feedAction" data-feed="write">${icon('write')}글쓰기</button>`}
  <div class="daily ${a ? '' : 'solo'}"><div class="feedPane"><div class="feedTabs" role="group" aria-label="피드 보기">${tab('timeline', '타임라인')}${tab('articles', '아티클')}</div>
  ${feedView === 'timeline' ? feedTimeline(list, a) : feedArticles(list, a)}</div>${a ? reader(a) : ''}</div>`
}
const POST_LIMIT = 500
const notReady = () => written.text.length > POST_LIMIT || (!written.text.trim() && !written.photo)
const postCount = () => `${written.text.length} / ${POST_LIMIT}`
// Compose belongs to Feed, so the menu keeps Feed selected.
function compose() {
  page = 'feed'
  return `<button class="feedAction primary" form="post" ${notReady() ? 'disabled' : ''}>게시</button>
  <form id="post"><div class="writer">${portrait(5)}<strong>${profileName}</strong><small>피드에 게시</small></div>
  <label class="postField"><textarea aria-label="글쓰기" placeholder="내용을 입력하세요" rows="4">${esc(written.text)}</textarea><span class="postCount ${written.text.length > POST_LIMIT ? 'over' : ''}">${postCount()}</span></label>
  <label class="addPhoto">${icon('photo')}사진<input type="file" accept="image/*"></label>
  ${written.photo ? `<div class="writtenPhoto"><img src="${written.photo}" alt="사진"><button type="button" class="square" data-feed="unphoto" aria-label="사진 빼기">${icon('close')}</button></div>` : ''}</form>`
}
// Runs before the shared click handler, which then focuses the field this opens.
document.addEventListener('click', ({ target }) => {
  const act = target.closest('[data-feed]')?.dataset.feed
  if (act === 'write') {
    go('compose')
    // On a phone the focus would raise the keyboard during the page push.
    if (!mobile.matches) host.querySelector('#post textarea').focus()
    return
  }
  if (act === 'unphoto') {
    written.photo = ''
    return refresh()
  }
  if (act) {
    feedView = act
    refresh()
    host.querySelector(mobile.matches ? 'main' : '.digest').scrollTop = 0
    return host.querySelector(`[data-feed="${act}"]`).focus({ preventScroll: true })
  }
  const opened = target.closest('[data-do^="note:"]')
  if (opened) {
    const a = articles[opened.dataset.do.split(':')[1]]
    if (memoDrafts.has(a.id)) return
    memoDrafts.set(a.id, a.note)
    return refresh()
  }
  const ended = target.closest('[data-memo]')
  if (!ended) return
  const [end, id] = ended.dataset.memo.split(':'),
    a = articles[id]
  if (end === 'save') {
    a.note = memoDrafts.get(a.id).trim()
    a.noteTime = new Date().toTimeString().slice(0, 5)
  }
  memoDrafts.delete(a.id)
  refresh()
})
document.addEventListener('input', ({ target }) => {
  if (target.dataset.memoText) memoDrafts.set(+target.dataset.memoText, target.value)
  if (target.matches('#post textarea')) {
    written.text = target.value
    host.querySelector('[form="post"]').disabled = notReady()
    const count = host.querySelector('.postCount')
    count.textContent = postCount()
    count.classList.toggle('over', written.text.length > POST_LIMIT)
  }
})
document.addEventListener('change', ({ target }) => {
  if (!target.matches('#post [type="file"]') || !target.files[0]) return
  written.photo = URL.createObjectURL(target.files[0])
  refresh()
})
document.addEventListener('submit', ({ target }) => {
  if (target.id !== 'post' || notReady()) return
  ownPosts.unshift({ text: written.text.trim(), photo: written.photo, time: new Date().toTimeString().slice(0, 5) })
  written = { text: '', photo: '' }
  feedView = 'timeline'
  go('feed', { scroll: { '.digest': [0, 0], main: [0, 0] } })
})
document.addEventListener(
  'toggle',
  ({ target }) => {
    if (target.dataset.day) openDays[target.open ? 'add' : 'delete'](target.dataset.day)
  },
  true,
)
