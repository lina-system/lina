// Desk tools. Each is a definition in the shape of contracts/openapi/goals.yaml, drawn by one function per kind of part.
const takes = [1, 2, 3].map((n) => ({ id: 'mix' + n, name: `항구의 밤 믹스 ${n}`, by: `하루 · 12월 ${n === 1 ? 5 : 6}일`, length: 214 }))
const tools = [
  {
    title: '검토 목록',
    fields: { state: [['waiting', '대기'], ['reviewed', '검토함'], ['returned', '돌려보냄']] },
    sources: { items: [] },
    layout: [
      { kind: 'input', source: 'items', fields: [['title', '검토할 것'], ['note', '메모']] },
      { kind: 'status', source: 'items', key: 'state' },
      { kind: 'collection', label: '검토할 항목', source: 'items', fields: [['title', '검토할 것'], ['state', '상태'], ['note', '메모']] },
    ],
  },
  {
    title: '믹스 비교',
    folder: 'studio/notes/mix',
    fields: {},
    sources: {
      notes: [
        { item: 'mix2', at: '1:12', note: '보컬이 더 잘 자리 잡았어요' },
        { item: 'mix1', at: '0:48', note: '드럼이 조금 묻혀요' },
        { item: 'mix3', at: '2:05', note: '끝부분 리버브가 길어요' },
      ],
    },
    layout: [
      { kind: 'preview', of: takes },
      { kind: 'choice', label: '고른 믹스', of: takes },
      { kind: 'collection', label: '들은 의견', source: 'notes', fields: [['item', '믹스'], ['at', '위치'], ['note', '의견']] },
    ],
    current: 'mix2',
    chosen: 'mix2',
    position: 72,
    playing: true,
  },
].map((tool) => ({ filter: '', sort: null, draft: {}, playing: false, rate: 1, ...tool }))
let tool = 0
const rates = [1, 1.25, 1.5, 2, 0.75]
const clock = (s) => `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, '0')}`
// The heights of a take's 60 bars, 0 to 1. The prototype has no sound to decode.
const peaks = Array.from({ length: 60 }, (_, i) => 0.25 + 0.7 * Math.abs(Math.sin(i * 1.7) * Math.cos(i * 0.35)))
const isPlayed = (t, i) => (i + 0.5) / peaks.length <= t.position / takes.find((x) => x.id === t.current).length
const shownValue = (t, key, value = '') =>
  takes.find((x) => key === 'item' && x.id === value)?.name ?? t.fields[key]?.find(([v]) => v === value)?.[1] ?? value

const toolParts = {
  input: (t, p) =>
    `<form class="view-input" id="tool-add">${p.fields.map(([key, name]) => `<label class="view-field"><span>${name}</span><input name="${key}" data-tool="${key}" value="${esc(t.draft[key])}"></label>`).join('')}<button type="submit" class="view-button">${icon('plus')}추가</button></form>`,
  status: (t, p) => {
    const rows = t.sources[p.source]
    const tabs = [['', '전체', rows.length], ...t.fields[p.key].map(([v, name]) => [v, name, rows.filter((r) => r[p.key] === v).length])]
    return `<div class="view-filter" role="group">${tabs.map(([v, name, n]) => `<button type="button" data-do="toolFilter:${v}" aria-pressed="${t.filter === v}">${name}<span class="view-count">${n}</span></button>`).join('')}</div>`
  },
  collection: (t, p) => {
    const all = t.sources[p.source]
    const rows = t.filter ? all.filter((r) => r.state === t.filter) : [...all]
    if (!rows.length) {
      const form = t.layout.find((x) => x.kind === 'input')
      const title = (t.filter && all.length ? shownValue(t, 'state', t.filter) + ' 항목' : p.label) + '이 없어요'
      const action = all.length ? btn('toolFilter:', '전체', 'view-quiet') : btn('toolFocus', icon('plus') + form.fields[0][1] + ' 추가', 'view-quiet')
      return `<div class="view-empty"><span class="view-empty-mark">${icon('list')}</span><p>${title}</p>${action}</div>`
    }
    const { key, by: way } = t.sort ?? {}
    if (key) rows.sort((a, b) => way * shownValue(t, key, a[key]).localeCompare(shownValue(t, key, b[key]), 'ko', { numeric: true }))
    const head = ([k, name]) =>
      `<th${k === key ? ` aria-sort="${way === 1 ? 'ascending' : 'descending'}"` : ''}><button type="button" data-do="toolSort:${k}">${name}${k === key ? `<span aria-hidden="true">${way === 1 ? '↑' : '↓'}</span>` : ''}</button></th>`
    return `<h3 class="view-label">${p.label}<span>${rows.length}</span></h3><div class="view-table"><table><thead><tr>${p.fields.map(head).join('')}</tr></thead><tbody>${rows.map((r) => `<tr>${p.fields.map(([k]) => `<td>${esc(shownValue(t, k, r[k]))}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`
  },
  preview: (t, p) => {
    const now = p.of.find((x) => x.id === t.current)
    const row = (x, i) =>
      `<li><button type="button" class="view-take" data-do="toolTake:${x.id}" ${x === now ? 'aria-current="true"' : ''}><span class="view-take-mark">${x === now ? icon(t.playing ? 'wave' : 'pause') : i + 1}</span><span class="view-take-name"><span>${x.name}</span><small>${x.by}</small></span><span class="view-take-time">${clock(x.length)}</span></button></li>`
    return `<div class="view-tabs" role="tablist">${p.of.map((x) => `<button type="button" role="tab" class="view-tab" data-do="toolTake:${x.id}" aria-selected="${x === now}">${x.name}</button>`).join('')}</div>
    <div class="view-takes"><ol>${p.of.map(row).join('')}</ol><div class="view-player"><div class="view-player-head"><span class="view-player-mark">${icon('sound')}</span><span class="view-take-name"><b>${now.name}</b><small>${now.by}</small></span></div>
    <div class="view-wave" style="--played:${t.position / now.length}"><div class="view-bars" aria-hidden="true">${peaks.map((h, i) => `<i class="${isPlayed(t, i) ? 'is-played' : ''}" style="height:${Math.round(h * 100)}%"></i>`).join('')}</div><input type="range" aria-label="${now.name}" min="0" max="${now.length}" value="${t.position}" data-tool-seek></div>
    <div class="view-player-foot"><span data-tool-at>${clock(t.position)}</span><span class="view-player-keys">${btn('toolBack', icon('rewind') + '<span>15</span>', 'view-back', '15초 뒤로')}${btn('toolPlay', icon(t.playing ? 'pause' : 'play'), 'view-play', t.playing ? '일시 정지' : '재생')}${btn('toolRate', `<span>${t.rate}×</span>`, 'view-rate' + (t.rate === 1 ? '' : ' is-set'), '재생 속도 ' + t.rate + '배')}</span><span data-tool-left>-${clock((now.length - t.position) / t.rate)}</span></div></div></div>`
  },
  choice: (t, p) =>
    `<div class="view-chips" role="group" aria-label="${p.label}"><span class="view-chips-label">${p.label}</span>${p.of.map((x) => `<button type="button" class="view-chip" data-do="toolPick:${x.id}" aria-pressed="${x.id === t.chosen}">${x.id === t.chosen ? icon('check') : ''}${x.name}</button>`).join('')}</div>`,
}
function toolView(id) {
  tool = +id
  const t = tools[tool]
  return `<div class="view">${mobile.matches ? `<h2 class="view-title">${t.title}</h2>` : ''}${t.layout.map((p) => `<section class="view-part">${toolParts[p.kind](t, p)}</section>`).join('')}</div>`
}
// A window's tool has one bar: where it is, its name and how much it holds, then what it offers and Close.
function toolBar(id) {
  const t = tools[id]
  const place = t.folder ? '도구 · ' + t.folder : '도구'
  const held = t.folder ? `파일 ${takes.length}개` : `항목 ${t.sources.items.length}개`
  return `<header class="view-bar"><p class="view-place">${place}</p><h1 class="view-title">${t.title}</h1><p class="view-meta">보기 · ${held}</p>${btn('toolShare', icon('people') + '같이 쓰기', 'view-share')}${btn('back', icon('close'), 'square', '닫기')}</header>`
}
const toolRows = () =>
  `<h2>도구</h2><div class="view-list">${tools.map((t, i) => `<div class="toolRow">${btn('tool:' + i, icon('panel') + t.title, 'row')}${btn('pinTool:' + i, t.pin ? '★' : '☆', 'square', t.title + (t.pin ? ' 핀 해제' : ' 핀 고정'))}</div>`).join('')}</div>`
// Pinned tools stand in the menu only while there are any.
const pinnedTools = () => tools.flatMap((t, i) => (t.pin ? [[t, i]] : []))
function addToTool(values) {
  const t = tools[tool]
  if (!Object.values(values).some((v) => v.trim())) return
  t.sources[t.layout.find((p) => p.kind === 'input').source].push(values)
  t.draft = {}
}
function seekTool(seconds) {
  const t = tools[tool],
    { length } = takes.find((x) => x.id === t.current)
  t.position = Math.min(length, Math.max(0, seconds))
  $('.view-wave').style.setProperty('--played', t.position / length)
  document.querySelectorAll('.view-bars i').forEach((bar, i) => bar.classList.toggle('is-played', isPlayed(t, i)))
  $('[data-tool-at]').textContent = clock(t.position)
  $('[data-tool-left]').textContent = '-' + clock((length - t.position) / t.rate)
}
const toolActions = {
  tool: (i) => go('view/' + i),
  toolShare: () => {},
  toolFilter: (v) => (tools[tool].filter = v),
  toolFocus: () => requestAnimationFrame(() => $('#tool-add input').focus()),
  toolSort: (key) => {
    const t = tools[tool]
    t.sort = t.sort?.key !== key ? { key, by: 1 } : t.sort.by === 1 ? { key, by: -1 } : null
  },
  toolTake: (id) => Object.assign(tools[tool], { current: id, position: 0, playing: false }),
  toolPick: (id) => (tools[tool].chosen = id),
  toolPlay: () => (tools[tool].playing = !tools[tool].playing),
  toolBack: () => seekTool(tools[tool].position - 15),
  toolRate: () => (tools[tool].rate = rates[(rates.indexOf(tools[tool].rate) + 1) % rates.length]),
}
