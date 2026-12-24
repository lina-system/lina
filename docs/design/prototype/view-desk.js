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
function inspector(f) {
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
function desk() {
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
