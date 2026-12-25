const labels = {
  search: '검색',
  todo: '할 일',
  scenario: '시나리오',
  feed: '피드',
  compose: '글쓰기',
  world: '타임라인',
  desk: '데스크',
  settings: '설정',
  nodes: '노드',
  me: '나',
  notices: '알림',
  talk: '대화',
  profile: '프로필',
  menu: '메뉴',
}
Object.assign(paths, {
  share: 'M5 10H3v11h18V10h-2M12 15V2m-5 5 5-5 5 5',
  heart: 'M12 21 3 12C-3 4 7-1 12 6c5-7 15-2 9 6Z',
  more: 'M4 12h.5M12 12h.5M20 12h.5',
  copy: 'M8 8h12v13H8zM4 16H3V3h12v1',
  warning: 'm21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3M12 9v4M12 17h.01',
})
const options = new URLSearchParams(location.search),
  coreWord = { old: '코어 업데이트 필요', new: '앱 업데이트 필요' }[options.get('core')],
  coreNotice = coreWord ? `<div class="core-notice" role="status"><p class="banner">${icon('warning')}${coreWord}</p></div>` : '',
  recent = names.map((_, i) => i),
  saved = new Set(),
  discussions = new Map(),
  cards = []
let sharing = null,
  more = ''
const collections = { feed: articles, world: events, desk: files, scenario: recipes }
const responses = {
  feed: [
    '책장을 등지고 의자를 벽에서 반 걸음 떼 볼게요. 마지막 자음 뒤 반 초만 비교하면 차이가 들려요.',
    '발행일을 바꾼 이유가 결정 8분 전에 나왔어요. 두 발언의 시간을 함께 남겨요.',
    '분배금을 재투자한 기준으로 맞춰야 두 수익률을 비교할 수 있어요.',
    '격주 회수라면 서점마다 바구니 두 개 둘 자리가 필요해요.',
    '표가 끊어지는 곳마다 열 제목과 단위를 붙여 볼게요.',
    '킥의 꼬리부터 줄이고 베이스가 들어오는 두 마디를 들어 봐요.',
  ],
  world: [
    '강 쪽은 바람이 더 세요. 돌아올 땐 골목으로 걸어요.',
    '계피 향 나는 그 커피에 사과 파이가 잘 어울리겠어요.',
    '그 도록에서 제일 마음에 든 글자는 뭐였어요?',
    '볕 드는 벤치라면 저도 한참 앉아 있을 것 같아요.',
    '그 보랏빛이 강물에도 잠깐 비쳤어요.',
    '남은 42쪽 중에서 한 문장만 골라 같이 읽어요.',
  ],
  desk: [
    '첫차에서 내린 뒤 첫 배까지 20분 남아요.',
    '녹음비까지 더하면 ' + won(amount(latest(files[1]))) + '이에요.',
    '눈이 내린 능선에서 발자국 이야기로 제목이 바뀌었어요.',
    '부가세 10%를 더하면 550,000원이에요.',
    '위쪽 제목은 세로 화면에서 먼저 눈에 들어와요.',
    '북문 공사 때문에 남문으로 돌아가야 해요.',
    '걷기 코스가 41건으로 가장 많아요.',
  ],
}
function item(key) {
  const [kind, id] = key.split('/'),
    x = collections[kind][id]
  const [title, line, origin, thumb] = {
    feed: () => [x.title, x.body, x.source, x.hero?.file],
    world: () => [x.memo, x.text, names[x.a]],
    desk: () => [
      x.name,
      latest(x),
      x.type,
      x.preview === 'page' ? `snow${x.versions.indexOf(latest(x))}.png` : null,
    ],
    scenario: () => [x.name, x.description, x.mine ? '내 시나리오' : '공식'],
  }[kind]()
  return {
    key,
    title,
    line: line.split('\n')[0],
    source: labels[kind] + ' · ' + origin,
    thumb,
    a: x.a,
    answer: kind === 'scenario' ? sample(x) : responses[kind][id],
  }
}
function thread(key) {
  if (!discussions.has(key)) {
    const [kind, id] = key.split('/'),
      e = events[id]
    discussions.set(key, {
      draft: '',
      like: false,
      shares: 0,
      replies: kind === 'world' ? [{ a: e.from, text: e.reply, time: plusMinutes(e.time, 3) }] : [],
    })
  }
  return discussions.get(key)
}
function reply(key, text) {
  const t = thread(key)
  t.replies.push({ a: null, text })
  t.draft = ''
  names.forEach((name, a) => {
    if (text.includes('@' + name)) t.replies.push({ a, text: item(key).answer })
  })
}
function bar(key) {
  const t = thread(key),
    [kind, id] = key.split('/'),
    a = articles[id]
  const tool = (cmd, k, label, n = '') =>
    btn(`${cmd}:${key}`, icon(k) + n, cmd === 'like' && t.like ? 'danger' : '', label)
  return (
    `<div class="social" data-item="${key}">${tool('comment', 'chat', '답글', t.replies.length)}${tool('like', 'heart', '반응', Number(t.like))}${tool('share', 'share', '공유', t.shares || '')}${tool('more', 'more', '더보기')}</div>` +
    (more === key
      ? `<div class="actions extras">${kind === 'feed' ? controls(a) + btn('mark:' + id, a.mark ? '밑줄 해제' : '밑줄') + btn('note:' + id, '메모') : btn('copy:' + key, '링크 복사') + btn('todoLink:' + key, '할 일로')}</div>`
      : '')
  )
}
function faces(cmd, order) {
  return `<div class="faces">${order.map((i) => btn(cmd + ':' + i, portrait(i) + names[i])).join('')}</div>`
}
function sheet(key) {
  const authors = new Set(thread(key).replies.map((r) => r.a)),
    order = [...recent]
  if (options.get('shareOrder') === 'commenters')
    order.sort((a, b) => Number(authors.has(b)) - Number(authors.has(a)))
  const x = item(key)
  const thumb = x.thumb ? `<img src="${demoAsset(x.thumb)}" alt="">` : icon(key.split('/')[0])
  return `<div class="sharePreview">${thumb}<strong class="cut">${esc(x.title)}</strong><small>${esc(x.source)}</small></div>${faces('sendCard', order)}<div class="shareActions">${btn('copy:' + key, icon('copy') + '링크 복사')}${btn('store:' + key, icon('desk') + '데스크에 저장')}${btn('todoLink:' + key, icon('todo') + '할 일로')}</div>`
}
function savedLinks() {
  return saved.size
    ? '<h2>저장한 링크</h2>' +
        [...saved].map((k) => btn('go:' + k, icon('clip') + esc(item(k).title), 'row')).join('')
    : ''
}
function card(id) {
  const x = cards[id],
    compact = options.get('cardSize') === 'compact'
  return btn(
    'returnTo:' + id,
    `<span class="grow"><small>${x.source}</small><strong>${esc(x.title)}</strong>${compact ? '' : `<span>${esc(x.line)}</span>`}</span>` +
      (!compact && x.thumb ? `<img src="${demoAsset(x.thumb)}" alt="">` : ''),
    'refcard ' + (compact ? 'compact' : ''),
  )
}
function message(m) {
  if (m.card != null) return card(m.card)
  if (m.goal != null)
    return `<div class="mine">${esc(m.text)}<br>${btn('goal:' + m.goal, goals[m.goal].title, 'subtle')}</div>`
  return m.incoming
    ? `<div class="turn"><div class="by">${by(agent)}${replyMark()}</div><p>${esc(m.text)}</p></div>`
    : `<div class="mine">${esc(m.text)}</div>`
}
function shareWith(a) {
  const ref = sharing
  thread(ref.key).shares++
  messages[a].push({ card: cards.push(ref) - 1 }, { incoming: true, text: ref.answer })
  readingPlace.drop('agent:' + a)
  // On a phone the share page gives way to the conversation, so Back returns to the item.
  talk(a, null, { replace: current.sub === 'share' })
}
function remember(a) {
  recent.splice(recent.indexOf(a), 1)
  recent.unshift(a)
}
function hints(value) {
  const prefix = value.match(/@([^\s@]*)$/)?.[1] || ''
  return names.map((n, i) => (n.startsWith(prefix) ? btn('mention:' + i, '@' + n) : '')).join('')
}
function comments(key) {
  const x = item(key),
    t = thread(key)
  return `<div class="page stream">${key.startsWith('world/') ? post(events[key.split('/')[1]], true, true) : `<article class="context"><small>${x.source}</small>${btn('go:' + key, esc(x.title), 'row')}<p>${esc(x.line)}</p>${replies(key)}</article>`}</div>`
}
function replyForm(key) {
  const value = thread(key).draft
  return `<form id="comment" data-key="${key}"><div class="hints">${hints(value)}</div><div class="inline"><input name="text" placeholder="답글 또는 @멘션" autocomplete="off" value="${esc(value)}" required><button class="primary send" aria-label="등록">${icon('send')}</button></div></form>`
}
