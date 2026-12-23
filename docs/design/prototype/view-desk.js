let folder = '전체',
  compare = null,
  sortKey = 'date',
  order = -1,
  calculator = false
const folders = ['전체', ...new Set(files.map((f) => f.goal))]
const inFolder = () => files.filter((f) => folder === '전체' || folder === f.goal)
const fileLabel = (f) =>
  `${icon(f.preview === 'grid' ? 'scenario' : f.preview === 'app' ? 'nodes' : 'feed')}<span class="grow">${f.name}<small>${f.type} · ${f.date}</small></span>`
const fileHead = (f) =>
  `<span class="head">${icon('desk')}<span class="grow cut">${f.name}</span><small>${f.type} · v${f.versions.length} 현재</small>${icon('next')}</span>`
function restore(i) {
  const f = files[i]
  f.versions.push(f.versions[compare])
  f.date = '12/15 17:12'
  compare = null
  notify('v' + f.versions.length + ' 복원 완료')
}
function phoneInspector(f) {
  const n = f.versions.length,
    old = f.versions[compare]
  return `<div class="inspector"><div class="inline">${by(f.a)}<small>${f.goal} › ${f.run}</small></div>
  <h2>${f.name}</h2><small>${f.type} · ${f.size} KB · ${f.date}</small>
  ${bar(`desk/${f.id}`)}<div class="actions versions">${f.versions.map((v, i) => (i ? '<small>→</small>' : '') + btn(`version:${i}:${f.id}`, `v${i + 1}${i === n - 1 ? ' 현재' : ''}`, i === (compare ?? n - 1) ? 'active' : '')).join('')}</div>
  <div class="${old ? 'split' : ''}">${old ? `<div><small>v${compare + 1}</small>${preview(f, old, latest(f))}</div>` : ''}<div>${old ? `<small>v${n} 현재</small>` : ''}${preview(f, latest(f), old)}</div></div>
  <div class="actions">${old ? btn(`restore:${f.id}`, `v${compare + 1} 복원`, 'primary') + btn('exitDiff', '비교 닫기') : btn(`version:${n - 2}:${f.id}`, '이전 버전 비교')}
  ${f.preview === 'page' ? `<a href="${demoAsset(`snow${f.versions.indexOf(latest(f))}.pdf`)}" target="_blank">PDF 열기 ↗</a>` : ''}
  ${f.preview === 'app' ? btn('calc', '웹 앱 실행') : ''}${f.preview === 'grid' ? btn('useCSV', '계산기로 열기') : ''}
  ${btn('pin:' + f.id, f.pin ? '핀 해제' : '핀 고정')}</div>
  ${calculator && f.preview === 'app' ? `<form id="cost"><label>제작비 데이터.csv<input type="number" min="0" value="${amount(latest(files[1]))}"></label><label>세율 (%)<input type="number" min="0" max="100" value="10"></label><output>${won(amount(latest(files[1])) * 1.1)}</output></form>` : ''}
  <h3>연결</h3><div class="links">${btn('talk:' + f.a, icon('chat') + `<span class="grow">${names[f.a]}<small>${f.run}</small></span>${icon('next')}`, 'row')}${tasks.map((t, i) => (t.goal === f.goal && !t.done ? btn('jump:' + i, icon('todo') + `<span class="grow">${esc(t.title)}<small>${esc(t.note)}</small></span>${icon('next')}`, 'row') : '')).join('')}</div></div>`
}
function phoneDesk() {
  const list = inFolder()
  const crumb = `<div class="actions crumb">${btn('folder:0', icon('desk') + ' 데스크')} › ${select('folder', folders, folder, '경로')}<small>${list.length}개</small></div>`
  const cols = { name: '파일', a: '수정자', date: '수정일', size: '크기', type: '종류' }
  const val = (x) => (sortKey === 'a' ? names[x.a] : x[sortKey])
  list.sort((x, y) => order * String(val(x)).localeCompare(String(val(y)), 'ko', { numeric: true }))
  return `<div class="wide">${savedLinks()}${files.some((f) => f.pin) ? '<h2>핀 고정</h2>' : ''}<div class="pins">${files
    .filter((x) => x.pin)
    .map((x) =>
      btn('file:' + x.id, `<div>${preview(x)}</div><b>${x.name}</b><small>${x.type}</small>`, 'pin'),
    )
    .join('')}</div>${crumb}<div class="scrollX"><div class="fileTable">${Object.entries(cols)
    .map(([k, s]) => btn('sort:' + k, s + (k === sortKey ? (order === 1 ? ' ↑' : ' ↓') : '')))
    .join(
      '',
    )}${list.map((x) => btn('file:' + x.id, `<b>${x.name}</b>${by(x.a)}<span>${x.date}</span><span>${x.size} KB</span><span>${x.type}</span>`, 'fileRow')).join('')}</div></div></div>`
}

// The desktop Desk. Its own controls carry data-desk, so app.js keeps the shared actions only.
const inboxGoals = ['정산', '설문']
let deskFind = '',
  deskType = '',
  filtering = false,
  finding = false,
  editing = false
const closedGroups = new Set()
const deskBtn = (key, label, cls = '', attrs = '') =>
  `<button type="button" data-desk="${key}" class="${cls}" ${attrs}>${label}</button>`
const isTool = (f) => f.preview === 'app'
const kindOf = (f) => (f.name.includes('.') ? f.name.split('.').at(-1).toUpperCase() : f.type)
const deskMatches = () =>
  files.filter(
    (f) =>
      !isTool(f) &&
      (!deskType || kindOf(f) === deskType) &&
      f.name.toLowerCase().includes(deskFind.trim().toLowerCase()),
  )
const deskValue = (f) => (sortKey === 'a' ? names[f.a] : f[sortKey])
const deskOrder = (list) =>
  list.sort((x, y) => order * String(deskValue(x)).localeCompare(String(deskValue(y)), 'ko', { numeric: true }))
const deskHead = (title, count) => `<h2>${title}${count == null ? '' : `<small>${count}</small>`}</h2>`
const deskCard = (f) =>
  btn(
    'file:' + f.id,
    `<span class="deskArt" data-kind="${f.preview}" aria-hidden="true"><b>${kindOf(f)}</b><i></i></span><strong>${f.name.replace(/\.[^.]+$/, '')}</strong><small>${f.size} KB · ${f.goal ?? '인박스'} · ${f.date}</small>`,
    'deskCard',
    f.name,
  )
const deskFile = (f, depth = 0) =>
  `<div class="deskLine" style="--depth:${depth}">${btn('file:' + f.id, `<span>${icon('feed')}${esc(f.name)}</span>${by(f.a)}<span>${f.date}</span><span>${f.size} KB</span><span>${kindOf(f)}</span>`, 'deskRow')}${btn('pin:' + f.id, f.pin ? '★' : '☆', 'deskStar', f.name + (f.pin ? ' 핀 해제' : ' 핀 고정'))}</div>`
function deskFolder(goal) {
  const inside = files.filter((f) => f.goal === goal && !isTool(f)),
    open = folder === goal
  return (
    btn(
      'folder:' + (open ? 0 : folders.indexOf(goal)),
      `<span>${icon('desk')}${goal}</span><span>파일 ${inside.length}개</span>`,
      'deskRow deskFolder' + (open ? ' isOpen' : ''),
    ) + (open ? deskOrder(inside).map((f) => deskFile(f, 1)).join('') : '')
  )
}
function deskTable() {
  const cols = { name: '파일', a: '수정자', date: '수정일', size: '크기', type: '종류' }
  const head = `<div class="deskCols">${Object.entries(cols)
    .map(([k, s]) => btn('sort:' + k, `${s}<i aria-hidden="true">${k === sortKey ? (order === 1 ? '↑' : '↓') : '↕'}</i>`, k === sortKey ? 'isSorted' : ''))
    .join('')}</div>`
  const group = (title, body) => `<h3>${title}</h3>${body || '<p class="deskEmpty">없음</p>'}`
  if (deskType || deskFind.trim()) {
    const found = deskOrder(deskMatches())
    const places = [...new Set(found.map((f) => f.goal))]
    return (
      head +
      (places
        .map((goal) => {
          const here = found.filter((f) => f.goal === goal)
          return group([goal ?? '인박스', `${deskType || '파일'} ${here.length}개`].join(' · '), here.map((f) => deskFile(f)).join(''))
        })
        .join('') || '<p class="deskEmpty">결과 없음</p>')
    )
  }
  const goals = [...new Set(files.map((f) => f.goal))].filter(Boolean)
  return (
    head +
    group(
      '인박스',
      goals.filter((g) => inboxGoals.includes(g)).map(deskFolder).join('') +
        deskOrder(files.filter((f) => !f.goal)).map((f) => deskFile(f)).join(''),
    ) +
    group('영역', goals.filter((g) => !inboxGoals.includes(g)).map(deskFolder).join('')) +
    group(
      '도구',
      files.filter(isTool).map((f) => btn('file:' + f.id, `<span>${icon('nodes')}${f.name}</span>`, 'deskRow deskFolder')).join(''),
    )
  )
}
const deskFilters = () =>
  `<div class="deskFilters"><label>종류<select data-desk-type aria-label="종류"><option value="">전체</option>${[...new Set(files.filter((f) => !isTool(f)).map(kindOf))]
    .sort()
    .map((k) => `<option ${k === deskType ? 'selected' : ''}>${k}</option>`)
    .join('')}</select></label>${deskType ? deskBtn('clear', '필터 해제') : ''}</div>`
const deskField = () =>
  `<label class="deskSearch">${icon('search')}<input data-desk-find aria-label="파일 검색" placeholder="파일 검색" value="${esc(deskFind)}"></label>`
function desk() {
  if (mobile.matches) return phoneDesk()
  const recentFiles = files.filter((f) => !isTool(f)).sort((x, y) => y.date.localeCompare(x.date)).slice(0, 4)
  return `<div class="deskPage">${savedLinks()}<div class="deskBar">${deskField()}${deskBtn('filter', `필터${deskType ? '<b>1</b>' : ''}<i aria-hidden="true"></i>`, 'deskPill' + (deskType ? ' isOn' : ''), `aria-expanded="${filtering}"`)}<label class="deskUpload">파일 올리기<input type="file" data-desk-upload></label></div>${filtering ? deskFilters() : ''}
  ${folder === '전체' ? deskHead('최근 파일', recentFiles.length) + `<div class="deskCards">${recentFiles.map(deskCard).join('')}</div>` : `<nav class="deskCrumb" aria-label="경로">${btn('folder:0', icon('desk') + '데스크')}<span>›</span><span>${inboxGoals.includes(folder) ? '인박스' : '영역'}</span><span>›</span><b>${folder}</b></nav>`}
  <div class="deskTable" id="deskTable">${deskTable()}</div></div>`
}
// An open file or tool: the Desk stays beside it as one column.
function deskColumn(f) {
  const found = deskMatches()
  const leaf = (x, depth) => btn('file:' + x.id, `${icon('feed')}<span class="grow">${esc(x.name)}</span>`, 'deskLeaf' + (x === f ? ' isOpen' : '')).replace('<button', `<button style="--depth:${depth}"`)
  const branch = (key, label, depth, body) =>
    deskBtn('fold:' + key, `<i aria-hidden="true"></i>${icon('desk')}<span class="grow">${label}</span>`, 'deskLeaf isFolder', `style="--depth:${depth}" aria-expanded="${!closedGroups.has(key)}"`) +
    (closedGroups.has(key) ? '' : body)
  const goals = [...new Set(found.map((x) => x.goal))].filter(Boolean)
  const place = (goal) => branch(goal, goal, 1, found.filter((x) => x.goal === goal).map((x) => leaf(x, 2)).join(''))
  return `<div class="deskSide"><div class="deskSideTools">${deskBtn('find', icon('search'), 'square', `aria-label="파일 검색" aria-expanded="${finding}"`)}${deskBtn('filter', icon('settings'), 'square', `aria-label="필터" aria-expanded="${filtering}"`)}</div>${finding ? deskField() : ''}${filtering ? deskFilters() : ''}
  <div class="deskTree"><h2>파일</h2>${branch('inbox', '인박스', 0, goals.filter((g) => inboxGoals.includes(g)).map(place).join('') + found.filter((x) => !x.goal).map((x) => leaf(x, 1)).join(''))}${branch('areas', '영역', 0, goals.filter((g) => !inboxGoals.includes(g)).map(place).join(''))}</div>
  ${deskHead('도구')}${files.filter(isTool).map((x) => btn('file:' + x.id, icon('nodes') + `<span class="grow">${x.name}</span>`, 'deskLeaf' + (x === f ? ' isOpen' : ''))).join('')}</div>`
}
// Two texts side by side: the lines they share, in order, stand level; the rest is removed on the left or added on the right.
function deskPairs(before, after) {
  const a = before.split('\n'),
    b = after.split('\n'),
    pairs = []
  let i = 0,
    j = 0
  while (i < a.length || j < b.length) {
    const next = a.slice(i).findIndex((line) => b.slice(j).includes(line))
    const at = next < 0 ? a.length : i + next,
      to = next < 0 ? b.length : b.indexOf(a[at], j)
    for (; i < at || j < to; ) pairs.push([i < at ? [++i, a[i - 1], '-'] : null, j < to ? [++j, b[j - 1], '+'] : null])
    if (next >= 0) pairs.push([[++i, a[i - 1], ''], [++j, b[j - 1], '']])
  }
  return pairs
}
function deskDiff(old, now, from, to) {
  const pairs = deskPairs(old, now),
    count = (side) => pairs.filter((p) => p[side]?.[2]).length
  const cell = (line) =>
    `<div class="${line?.[2] === '-' ? 'isGone' : line?.[2] ? 'isNew' : line ? '' : 'isNone'}">${line ? `<small>${line[0]}</small><b>${line[2] === '-' ? '−' : line[2]}</b><span>${esc(line[1])}</span>` : ''}</div>`
  return `<p class="deskSum"><b>v${from} → v${to}</b> 추가 ${count(1)}줄 · 삭제 ${count(0)}줄</p><div class="deskDiff"><strong>v${from}</strong><strong>v${to} 현재</strong>${pairs.map((p) => cell(p[0]) + cell(p[1])).join('')}</div>`
}
function inspector(f) {
  if (mobile.matches) return phoneInspector(f)
  const n = f.versions.length,
    now = latest(f),
    old = f.versions[compare],
    texts = ['text', 'grid'].includes(f.preview),
    tool = isTool(f)
  const actions = old || editing
    ? ''
    : `${texts ? deskBtn('edit', '편집', 'primary') : ''}${f.preview === 'page' ? `<a href="${demoAsset(`snow${f.versions.indexOf(now)}.pdf`)}" target="_blank">PDF 열기</a>` : ''}${tool ? btn('calc', '웹 앱 실행') : ''}${f.preview === 'grid' ? btn('useCSV', '계산기로 열기') : ''}`
  const body = editing
    ? `<div class="deskEdit"><label>내 초안<textarea data-desk-draft>${esc(now)}</textarea></label><div class="actions">${deskBtn('save:' + f.id, '저장', 'primary')}${deskBtn('cancel', '취소')}</div></div>`
    : old
      ? (texts ? deskDiff(old, now, +compare + 1, n) : `<div class="deskPair"><div><small>v${+compare + 1}</small>${preview(f, old)}</div><div><small>v${n} 현재</small>${preview(f, now)}</div></div>`) +
        `<div class="actions">${btn('restore:' + f.id, `v${+compare + 1} 복원`, 'primary')}${btn('exitDiff', '비교 닫기')}</div>`
      : `<div class="deskSheet" data-kind="${f.preview}">${preview(f)}</div>`
  return `${deskColumn(f)}<article class="deskFile"><header class="deskFileHead"><small>${[f.goal ? (inboxGoals.includes(f.goal) ? '인박스' : '영역') : null, f.goal ?? '인박스'].filter(Boolean).join(' › ')}</small><h2>${esc(f.name)}</h2><small class="deskMeta">${f.size} KB · ${kindOf(f)}</small><div class="actions">${actions}</div>${btn('back', icon('close'), 'square', '닫기')}</header>
  <div class="deskFileBody"><div class="versions deskVersions"><div class="deskSegments">${f.versions.map((v, i) => btn(`version:${i}:${f.id}`, `v${i + 1}${i === n - 1 ? ' 현재' : ''}`, i === +(compare ?? n - 1) ? 'isOpen' : '')).join('')}</div>${by(f.a)}<small>${f.run} · ${f.date}</small></div>
  ${body}${calculator && tool ? `<form id="cost"><label>제작비 데이터.csv<input type="number" min="0" value="${amount(latest(files[1]))}"></label><label>세율 (%)<input type="number" min="0" max="100" value="10"></label><output>${won(amount(latest(files[1])) * 1.1)}</output></form>` : ''}
  ${deskHead('버전 기록', n)}<div class="deskHistory">${f.versions
    .map((v, i) => `<div class="${i === n - 1 ? 'isOpen' : ''}"><b>v${i + 1}</b>${by(f.a)}${i === n - 1 ? `<small>${f.date}</small><strong>현재</strong>` : i === +(compare ?? -1) ? '<strong>비교 중</strong>' : deskBtn(`restore:${f.id}:${i}`, `v${i + 1} 복원`)}</div>`)
    .reverse()
    .join('')}</div>
  <h2>연결</h2><div class="links">${btn('talk:' + f.a, icon('chat') + `<span class="grow">${names[f.a]}<small>${f.run}</small></span>${icon('next')}`, 'row')}${tasks.map((t, i) => (t.goal === f.goal && !t.done ? btn('jump:' + i, icon('todo') + `<span class="grow">${esc(t.title)}<small>${esc(t.note)}</small></span>${icon('next')}`, 'row') : '')).join('')}</div>${bar(`desk/${f.id}`)}</div></article>`
}
const deskActions = {
  filter: () => (filtering = !filtering),
  find: () => (finding = !finding),
  clear: () => (deskType = ''),
  fold: (key) => closedGroups.delete(key) || closedGroups.add(key),
  edit: () => (editing = true),
  cancel: () => (editing = false),
  save: (i) => {
    const text = document.querySelector('[data-desk-draft]').value
    if (text !== latest(files[i])) files[i].versions.push(text)
    editing = false
  },
  restore: (i, version) => {
    compare = +version
    restore(i)
  },
}
document.addEventListener('click', (e) => {
  if (e.target.closest('[data-do]')) editing = false
  const command = e.target.closest('[data-desk]')?.dataset.desk
  if (!command) return
  const [key, ...rest] = command.split(':')
  deskActions[key](...rest)
  refresh()
  if (key === 'find' && finding) document.querySelector('[data-desk-find]').focus()
  if (key === 'edit') document.querySelector('[data-desk-draft]').focus()
})
document.addEventListener('input', ({ target: t }) => {
  if (!t.matches('[data-desk-find]')) return
  deskFind = t.value
  const table = document.querySelector('#deskTable')
  if (table) table.innerHTML = deskTable()
  else {
    refresh()
    const field = document.querySelector('[data-desk-find]')
    field.focus()
    field.setSelectionRange(deskFind.length, deskFind.length)
  }
})
document.addEventListener('change', async ({ target: t }) => {
  if (t.matches('[data-desk-type]')) {
    deskType = t.value
    refresh()
  }
  if (!t.matches('[data-desk-upload]') || !t.files[0]) return
  const { name, size } = t.files[0]
  if (files.some((f) => f.name === name)) return notify('같은 이름의 파일 있음')
  const text = await t.files[0].text()
  files.push({ id: files.length, name, type: '문서', goal: null, a: 5, date: '12/15 17:12', size: Math.ceil(size / 1024), run: '업로드', preview: 'text', versions: [text], pin: false })
  refresh()
})
