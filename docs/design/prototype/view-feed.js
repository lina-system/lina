let selection = ''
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
function feed(id) {
  const list = articles.filter((a) => !a.hidden),
    a = list.find((x) => x.id === (id ?? 0)) || list[0]
  if (mobile.matches && id != null) return reader(a)
  const date = (day) => (day === '오늘' ? '12월 15일' : '12월 14일')
  const story = (x) =>
    (x.id === lastSeen ? '<div class="since">지난번 이후</div>' : '') +
    btn(
      'article:' + x.id,
      `<strong>${x.title}</strong><p>${x.body.split('\n')[0]}</p><span class="sourceLine">${x.source} · ${date(x.day)}${x.read ? ` · ${x.read} 읽음` : ''}${portrait(x.a)}</span>`,
      'story ' + (!mobile.matches && a === x ? 'active' : ''),
    )
  const days = ['오늘', '어제'].map((day) => {
    const items = list.filter((x) => x.day === day),
      rows = items.map(story).join(''),
      title = `<h3>${date(day)}</h3>`
    if (mobile.matches || day === '오늘') return `<section class="day"><div class="dayHead">${title}</div>${rows}</section>`
    return `<details class="day" data-day="${day}" ${openDays.has(day) || items.includes(a) ? 'open' : ''}><summary>${title}<small>${items.length}</small><span><b class="unfold">펼치기</b><b class="fold">접기</b>${icon('next')}</span></summary>${rows}</details>`
  })
  return `<div class="daily"><div class="digest">${days.join('')}</div>${!mobile.matches ? reader(a) : ''}</div>`
}
// Runs before the shared click handler, which then focuses the field this opens.
document.addEventListener('click', ({ target }) => {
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
})
document.addEventListener(
  'toggle',
  ({ target }) => {
    if (target.dataset.day) openDays[target.open ? 'add' : 'delete'](target.dataset.day)
  },
  true,
)
