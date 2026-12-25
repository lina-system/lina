let folder = '전체',
  compare = null,
  opened = false,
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
  opened = false
  notify('v' + f.versions.length + ' 복원 완료')
}
// An earlier version either stands beside the current one or is opened on its own.
const versionActions = (f, mark = '') =>
  opened
    ? btn('exitDiff', '최신 보기', 'primary') + btn('compareNow', '현재 버전과 비교')
    : btn('restore:' + f.id, `${mark}v${+compare + 1} 복원`, 'primary') + btn('exitDiff', '비교 닫기')
const openVersion = (old) => (old && !opened ? btn('openVersion', `v${+compare + 1} 열기`) : '')
function phoneInspector(f) {
  const n = f.versions.length,
    old = f.versions[compare]
  return `<div class="inspector"><div class="inline">${by(f.a)}<small>${f.goal} › ${f.run}</small></div>
  <h2>${f.name}</h2><small>${f.type} · ${f.size} KB · ${f.date}</small>
  ${bar(`desk/${f.id}`)}<div class="actions versions">${f.versions.map((v, i) => (i ? '<small>→</small>' : '') + btn(`version:${i}:${f.id}`, `v${i + 1}${i === n - 1 ? ' 현재' : ''}`, i === (compare ?? n - 1) ? 'active' : '')).join('')}</div>${old && !opened ? `<div class="actions">${openVersion(old)}</div>` : ''}
  <div class="${old && !opened ? 'split' : ''}">${old && opened ? preview(f, old) : `${old ? `<div><small>v${compare + 1}</small>${preview(f, old, latest(f))}</div>` : ''}<div>${old ? `<small>v${n} 현재</small>` : ''}${preview(f, latest(f), old)}</div>`}</div>
  <div class="actions">${old ? versionActions(f) : btn(`version:${n - 2}:${f.id}`, '이전 버전 비교')}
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
  return `<div class="wide">${savedLinks()}${toolRows()}${files.some((f) => f.pin) ? '<h2>핀 고정</h2>' : ''}<div class="pins">${files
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
// Its icons are Lucide's (docs/licenses.md).
Object.assign(paths, {
  deskFolder: 'M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z',
  deskOpen: 'M6 14l1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2',
  deskFile: 'M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2zM14 2v5a1 1 0 0 0 1 1h5M10 9H8M16 13H8M16 17H8',
  deskCode: 'M6 22a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h8a2.4 2.4 0 0 1 1.704.706l3.588 3.588A2.4 2.4 0 0 1 20 8v12a2 2 0 0 1-2 2zM14 2v5a1 1 0 0 0 1 1h5M10 12.5 8 15l2 2.5M14 12.5l2 2.5-2 2.5',
  star: 'M11.525 2.295a.53.53 0 0 1 .95 0l2.31 4.679a2.12 2.12 0 0 0 1.595 1.16l5.166.756a.53.53 0 0 1 .294.904l-3.736 3.638a2.12 2.12 0 0 0-.611 1.878l.882 5.14a.53.53 0 0 1-.771.56l-4.618-2.428a2.12 2.12 0 0 0-1.973 0L6.396 21.01a.53.53 0 0 1-.77-.56l.881-5.139a2.12 2.12 0 0 0-.611-1.879L2.16 9.795a.53.53 0 0 1 .294-.906l5.165-.755a2.12 2.12 0 0 0 1.597-1.16z',
  pencil: 'M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497zM15 5l4 4',
  upload: 'M12 3v12M17 8l-5-5-5 5M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4',
  restore: 'M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8M3 3v5h5',
  eye: 'M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0M15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
  source: 'M16 18l6-6-6-6M8 6l-6 6 6 6',
  copy: 'M10 8h10a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H10a2 2 0 0 1-2-2V10a2 2 0 0 1 2-2zM4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2',
  commit: 'M3 12h6M15 12h6M15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
  sort: 'M7 15l5 5 5-5M7 9l5-5 5 5',
  sortUp: 'M5 12l7-7 7 7M12 19V5',
  sortDown: 'M12 5v14M19 12l-7 7-7-7',
})
const inboxGoals = ['정산', '설문']
let deskFind = '',
  deskType = '',
  filtering = false,
  choosing = false,
  finding = false,
  editing = false,
  asCode = false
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
// A page as its kind draws it. Paper and its grey lines are the same in both schemes.
const deskArt = (kind) =>
  `<svg width="200" height="140" viewBox="0 0 200 140"><rect class="paper" width="200" height="150" rx="6"/>${
    kind === 'grid'
      ? [0, 1, 2, 3, 4, 5].flatMap((r) => [0, 1, 2, 3].map((c) => `<rect ${r ? '' : 'class="ink"'} x="${12 + c * 46}" y="${14 + r * 20}" width="40" height="14" rx="2"/>`)).join('')
      : kind === 'images'
        ? '<path class="ink" d="M14 126 70 64l38 38 28-26 50 50Z"/><circle class="ink" cx="150" cy="38" r="14"/>'
        : `<rect class="ink" x="16" y="18" width="110" height="10" rx="3"/>${[168, 120, 168, 168, 120].map((w, i) => `<rect x="16" y="${36 + i * 18}" width="${w}" height="7" rx="3"/>`).join('')}`
  }</svg>`
const deskCard = (f) =>
  btn(
    'file:' + f.id,
    `<span class="deskArt" data-kind="${f.preview}" aria-hidden="true"><b>${kindOf(f)}</b>${deskArt(f.preview)}</span><strong>${f.name.replace(/\.[^.]+$/, '')}</strong><small>${f.size}KB · ${f.goal ?? '인박스'} · ${f.date}</small>`,
    'deskCard',
    f.name,
  )
const deskFile = (f, depth = 0) =>
  `<div class="deskLine" style="--depth:${depth}">${btn('file:' + f.id, `<span>${icon('deskFile')}${esc(f.name)}</span>${by(f.a)}<span>${f.date}</span><span>${f.size} KB</span><span>${kindOf(f)}</span>`, 'deskRow')}${btn('pin:' + f.id, icon('star'), 'deskStar' + (f.pin ? ' isOn' : ''), f.name + (f.pin ? ' 핀 해제' : ' 핀 고정'))}</div>`
const deskTools = (row) =>
  tools.map((t, i) => `<div class="deskLine">${row(t, i)}${btn('pinTool:' + i, icon('star'), 'deskStar' + (t.pin ? ' isOn' : ''), t.title + (t.pin ? ' 핀 해제' : ' 핀 고정'))}</div>`).join('')
function deskFolder(goal) {
  const inside = files.filter((f) => f.goal === goal && !isTool(f)),
    open = folder === goal
  return (
    btn(
      'folder:' + (open ? 0 : folders.indexOf(goal)),
      `<span>${icon(open ? 'deskOpen' : 'deskFolder')}${goal}</span><span>파일 ${inside.length}개</span>`,
      'deskRow deskFolder' + (open ? ' isOpen' : ''),
    ) + (open ? deskOrder(inside).map((f) => deskFile(f, 1)).join('') : '')
  )
}
function deskTable() {
  const cols = { name: '파일', a: '수정자', date: '수정일', size: '크기', type: '종류' }
  const head = `<div class="deskCols">${Object.entries(cols)
    .map(([k, s]) => btn('sort:' + k, s + icon(k !== sortKey ? 'sort' : order === 1 ? 'sortUp' : 'sortDown'), k === sortKey ? 'isSorted' : ''))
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
      files.filter(isTool).map((f) => btn('file:' + f.id, `<span>${icon('nodes')}${f.name}</span>`, 'deskRow deskFolder')).join('') +
        deskTools((t, i) => btn('tool:' + i, `<span>${icon('panel')}${t.title}</span>`, 'deskRow deskFolder')),
    )
  )
}
const deskKinds = () => ['', ...new Set(files.filter((f) => !isTool(f)).map(kindOf))].sort()
const deskFilters = () =>
  `<div class="deskFilters"><div class="deskField"><span aria-hidden="true">종류</span>${deskBtn('kinds', `${deskType ? icon('check') : ''}${deskType || '전체'}<i aria-hidden="true"></i>`, 'deskPill' + (deskType ? ' isOn' : ''), `role="combobox" aria-label="종류" aria-haspopup="listbox" aria-expanded="${choosing !== false}" ${choosing === false ? '' : `aria-controls="deskKinds" aria-activedescendant="deskKind-${choosing}"`}`)}${
    choosing === false
      ? ''
      : `<ul class="deskMenu" id="deskKinds" role="listbox" aria-label="종류">${deskKinds()
          .map((k, i) => `<li id="deskKind-${i}" role="option" data-desk="kind:${k}" aria-selected="${k === deskType}" class="${i === choosing ? 'isActive' : ''}"><span>${k === deskType ? icon('check') : ''}</span>${k || '전체'}</li>`)
          .join('')}</ul>`
  }</div>${deskType ? deskBtn('clear', '필터 지우기', 'deskClear') : ''}</div>`
const deskField = () =>
  `<label class="deskSearch">${icon('search')}<input data-desk-find aria-label="파일 검색" placeholder="파일 검색" value="${esc(deskFind)}">${finding ? '' : '<kbd aria-hidden="true">⌘K</kbd>'}</label>`
function desk() {
  if (mobile.matches) return phoneDesk()
  const recentFiles = files.filter((f) => !isTool(f)).sort((x, y) => y.date.localeCompare(x.date)).slice(0, 4)
  return `<div class="deskPage">${savedLinks()}<div class="deskBar">${deskField()}${deskBtn('filter', `필터${deskType ? '<b>1</b>' : ''}<i aria-hidden="true"></i>`, 'deskPill' + (deskType ? ' isOn' : ''), `aria-expanded="${filtering}"`)}<label class="deskUpload">${icon('upload')}파일 올리기<input type="file" data-desk-upload></label></div>${filtering ? deskFilters() : ''}
  ${folder === '전체' ? deskHead('최근 파일', recentFiles.length) + `<div class="deskCards">${recentFiles.map(deskCard).join('')}</div>` : `<nav class="deskCrumb" aria-label="경로">${btn('folder:0', icon('deskOpen') + '데스크')}<span>›</span><span>${inboxGoals.includes(folder) ? '인박스' : '영역'}</span><span>›</span><b>${folder}</b></nav>`}
  <div class="deskTable" id="deskTable">${deskTable()}</div></div>`
}
// An open file or tool: the Desk stays beside it as one column.
function deskColumn(f) {
  const found = deskMatches()
  const leaf = (x, depth) => btn('file:' + x.id, `${icon('deskFile')}<span class="grow">${esc(x.name)}</span>`, 'deskLeaf' + (x === f ? ' isOpen' : '')).replace('<button', `<button style="--depth:${depth}"`)
  const branch = (key, label, depth, body) =>
    deskBtn('fold:' + key, `<i aria-hidden="true"></i>${icon(closedGroups.has(key) ? 'deskFolder' : 'deskOpen')}<span class="grow">${label}</span>`, 'deskLeaf isFolder', `style="--depth:${depth}" aria-expanded="${!closedGroups.has(key)}"`) +
    (closedGroups.has(key) ? '' : body)
  const goals = [...new Set(found.map((x) => x.goal))].filter(Boolean)
  const place = (goal) => branch(goal, goal, 1, found.filter((x) => x.goal === goal).map((x) => leaf(x, 2)).join(''))
  return `<div class="deskSide"><div class="deskSideTools">${deskBtn('find', icon('search'), 'square', `aria-label="파일 검색" aria-expanded="${finding}"`)}${deskBtn('filter', icon('funnel'), 'square', `aria-label="필터" aria-expanded="${filtering}"`)}</div>${finding ? deskField() : ''}${filtering ? deskFilters() : ''}
  <div class="deskTree"><h2>파일</h2>${branch('inbox', '인박스', 0, goals.filter((g) => inboxGoals.includes(g)).map(place).join('') + found.filter((x) => !x.goal).map((x) => leaf(x, 1)).join(''))}${branch('areas', '영역', 0, goals.filter((g) => !inboxGoals.includes(g)).map(place).join(''))}</div>
  ${deskHead('도구')}${files.filter(isTool).map((x) => btn('file:' + x.id, icon('nodes') + `<span class="grow">${x.name}</span>`, 'deskLeaf' + (x === f ? ' isOpen' : ''))).join('')}${deskTools((t, i) => btn('tool:' + i, icon('panel') + `<span class="grow">${t.title}</span>`, 'deskLeaf'))}</div>`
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
const deskCounts = (added, gone) => `<span class="deskCounts"><b>+${added}</b><b>−${gone}</b></span>`
function deskDiff(name, old, now, from, to) {
  const pairs = deskPairs(old, now),
    count = (side) => pairs.filter((p) => p[side]?.[2]).length
  const cell = (line) =>
    `<div class="${line?.[2] === '-' ? 'isGone' : line?.[2] ? 'isNew' : line ? '' : 'isNone'}">${line ? `<small>${line[0]}</small><b>${line[2] === '-' ? '−' : line[2]}</b><span>${esc(line[1])}</span>` : ''}</div>`
  return `<p class="deskSum">${icon('commit')}<b>v${from} → v${to}</b>추가 ${count(1)}줄 · 삭제 ${count(0)}줄</p><div class="deskDiff"><header>${icon('deskCode')}<span class="grow">${esc(name)}</span>${deskCounts(count(1), count(0))}</header><strong>변경 전</strong><strong>변경 후</strong>${pairs.map((p) => cell(p[0]) + cell(p[1])).join('')}</div>`
}
const draftLines = (text) => text.split('\n').map((line) => `<li>${esc(line)}</li>`).join('')
const draftSize = (text) => `UTF-8 · ${text.split('\n').length}줄 · ${new TextEncoder().encode(text).length} B`
const deskSheet = (f, text) =>
  `<div class="deskSheet"><header><span class="deskMark">${icon('deskCode')}</span><span class="grow"><b>${esc(f.name)}</b><small>${esc(f.name)} · ${names[f.a]} · ${f.date} 수정</small></span><div class="deskSegments" role="group" aria-label="미리보기">${deskBtn('read', icon('eye') + '미리보기', asCode ? '' : 'isOpen', `aria-pressed="${!asCode}"`)}${deskBtn('code', icon('source') + '코드', asCode ? 'isOpen' : '', `aria-pressed="${asCode}"`)}</div>${deskBtn('copy:' + f.id, icon('copy'), 'square', 'aria-label="복사"')}</header>${asCode ? `<pre>${esc(text)}</pre>` : `<div>${preview(f, text)}</div>`}</div>`
function inspector(f) {
  if (mobile.matches) return phoneInspector(f)
  const n = f.versions.length,
    now = latest(f),
    old = f.versions[compare],
    texts = ['text', 'grid'].includes(f.preview),
    tool = isTool(f)
  const actions = old && opened
    ? versionActions(f)
    : old || editing
    ? ''
    : `${texts ? deskBtn('edit', icon('pencil') + '편집', 'primary') : ''}${f.preview === 'page' ? `<a href="${demoAsset(`snow${f.versions.indexOf(now)}.pdf`)}" target="_blank">PDF 열기</a>` : ''}${tool ? btn('calc', '웹 앱 실행') : ''}${f.preview === 'grid' ? btn('useCSV', '계산기로 열기') : ''}`
  const body = editing
    ? `<div class="deskEdit"><div class="deskDraft"><label for="deskDraft">텍스트 편집</label><small>${draftSize(now)}</small><div class="deskLines"><ol aria-hidden="true">${draftLines(now)}</ol><textarea id="deskDraft" data-desk-draft spellcheck="false">${esc(now)}</textarea></div></div><div class="actions">${deskBtn('save:' + f.id, icon('check') + '저장', 'primary')}${deskBtn('cancel', '취소')}</div></div>`
    : old && !opened
      ? (texts ? deskDiff(f.name, old, now, +compare + 1, n) : `<div class="deskPair"><div><small>v${+compare + 1}</small>${preview(f, old)}</div><div><small>v${n} 현재</small>${preview(f, now)}</div></div>`) +
        `<div class="actions deskCompare">${versionActions(f, icon('restore'))}</div>`
      : f.preview === 'text' ? deskSheet(f, old ?? now) : `<div class="deskSheet" data-kind="${f.preview}">${preview(f, old ?? now)}</div>`
  return `${deskColumn(f)}<article class="deskFile"><header class="deskFileHead"><small>${[f.goal ? (inboxGoals.includes(f.goal) ? '인박스' : '영역') : null, f.goal ?? '인박스'].filter(Boolean).join(' › ')}</small><h2>${esc(f.name)}</h2><small class="deskMeta">${f.size} KB · ${kindOf(f)}</small><div class="actions">${actions}</div>${btn('back', icon('close'), 'square', '닫기')}</header>
  <div class="deskFileBody"><div class="versions deskVersions"><div class="deskSegments">${f.versions.map((v, i) => btn(`version:${i}:${f.id}`, `v${i + 1}${i === n - 1 ? ' 현재' : ''}`, i === +(compare ?? n - 1) ? 'isOpen' : '')).join('')}</div>${by(f.a)}<small>${f.run} · ${f.date}</small>${openVersion(old)}</div>
  ${body}${calculator && tool ? `<form id="cost"><label>제작비 데이터.csv<input type="number" min="0" value="${amount(latest(files[1]))}"></label><label>세율 (%)<input type="number" min="0" max="100" value="10"></label><output>${won(amount(latest(files[1])) * 1.1)}</output></form>` : ''}
  ${deskHead('판 기록', n)}<div class="deskHistory">${f.versions
    .map((v, i) => `<div class="${i === n - 1 ? 'isOpen' : ''}"><b>v${i + 1}</b>${by(f.a)}${i === n - 1 ? `<small>${f.date}</small><strong>현재 판</strong>` : `${i === +(compare ?? -1) && !opened ? '<small>비교 중</small>' : ''}${deskBtn(`restore:${f.id}:${i}`, icon('restore') + '복원', '', `aria-label="v${i + 1} 복원"`)}`}</div>`)
    .reverse()
    .join('')}</div>
  <h2>연결</h2><div class="links">${btn('talk:' + f.a, icon('chat') + `<span class="grow">${names[f.a]}<small>${f.run}</small></span>${icon('next')}`, 'row')}${tasks.map((t, i) => (t.goal === f.goal && !t.done ? btn('jump:' + i, icon('todo') + `<span class="grow">${esc(t.title)}<small>${esc(t.note)}</small></span>${icon('next')}`, 'row') : '')).join('')}</div>${bar(`desk/${f.id}`)}</div></article>`
}
const deskActions = {
  filter: () => ((filtering = !filtering), (choosing = false)),
  kinds: () => (choosing = choosing === false ? deskKinds().indexOf(deskType) : false),
  kind: (key) => ((deskType = key), (choosing = false)),
  read: () => (asCode = false),
  code: () => (asCode = true),
  copy: (i) => navigator.clipboard?.writeText(latest(files[i])),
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
  if (key.startsWith('kind')) document.querySelector('[data-desk="kinds"]').focus()
})
// The kind menu takes a select's keys while its pill keeps the focus. A press elsewhere closes it.
document.addEventListener('keydown', (e) => {
  if (!e.target.matches?.('[data-desk="kinds"]') || (choosing === false && !e.key.startsWith('Arrow'))) return
  const last = deskKinds().length - 1
  if (e.key === 'Escape') choosing = false
  else if (e.key === 'Enter' || e.key === ' ') deskActions.kind(deskKinds()[choosing])
  else if (choosing === false) deskActions.kinds()
  else if (e.key === 'ArrowDown') choosing = Math.min(choosing + 1, last)
  else if (e.key === 'ArrowUp') choosing = Math.max(choosing - 1, 0)
  else if (e.key === 'Home') choosing = 0
  else if (e.key === 'End') choosing = last
  else return
  e.preventDefault()
  e.stopImmediatePropagation()
  refresh()
  document.querySelector('[data-desk="kinds"]').focus()
})
document.addEventListener('click', (e) => {
  if (choosing === false || e.target.closest('.deskField')) return
  choosing = false
  refresh()
})
document.addEventListener('input', ({ target: t }) => {
  if (t.matches('[data-desk-draft]')) {
    t.previousElementSibling.innerHTML = draftLines(t.value)
    document.querySelector('.deskDraft > small').textContent = draftSize(t.value)
  }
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
  if (!t.matches('[data-desk-upload]') || !t.files[0]) return
  const { name, size } = t.files[0]
  if (files.some((f) => f.name === name)) return notify('같은 이름의 파일 있음')
  const text = await t.files[0].text()
  files.push({ id: files.length, name, type: '문서', goal: null, a: 5, date: '12/15 17:12', size: Math.ceil(size / 1024), run: '업로드', preview: 'text', versions: [text], pin: false })
  refresh()
})
