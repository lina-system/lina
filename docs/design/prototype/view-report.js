let reportSize = 'm',
  pictureStep = '',
  pictureSeen = null
const reportShown = new Map()
const sizeNames = { s: '작게', m: '보통', l: '크게' }
const isNumber = (s) => /^\d+$/.test(s)
const chars = (body) => body.flatMap(([, ...values]) => values).join('').replace(/\s/g, '').length
const readingMinutes = (body) => Math.max(1, Math.ceil(chars(body) / 500))
function reportTable(head, lines) {
  const list = rows(lines),
    names = head.split(','),
    number = names.map((_, c) => (list.every((r) => isNumber(r[c])) ? ' class="num"' : ''))
  const cells = (r) => r.map((s, c) => `<td${number[c]}>${isNumber(s) ? Number(s).toLocaleString('ko-KR') : esc(s)}</td>`).join('')
  return `<div class="reportTable" tabindex="0" role="region" aria-label="표"><table><thead><tr>${names.map((s, c) => `<th${number[c]}>${esc(s)}</th>`).join('')}</tr></thead><tbody>${list.map((r) => `<tr>${cells(r)}</tr>`).join('')}</tbody></table></div>`
}
const reportBlocks = {
  h: (s) => `<h3>${esc(s)}</h3>`,
  p: (s) => `<p>${esc(s)}</p>`,
  lead: (s) => `<p class="lead">${esc(s)}</p>`,
  decision: (title, s) => `<div class="callout" role="note">${icon('warn')}<strong>결정 필요 · ${esc(title)}</strong><p>${esc(s)}</p></div>`,
  table: reportTable,
  quote: (s) => `<blockquote>${esc(s)}</blockquote>`,
  code: (lang, s) => `<div class="codeBlock"><small>${esc(lang)}</small><pre>${esc(s)}</pre></div>`,
  ol: (s) => `<ol>${s.split('\n').map((line) => `<li>${esc(line)}</li>`).join('')}</ol>`,
}
const segment = (label, items) =>
  `<div class="segment" role="group" aria-label="${label}">${items.map(([key, name, on]) => `<button type="button" data-do="${key}" aria-pressed="${on}">${name}</button>`).join('')}</div>`
function reportScreen({ id }) {
  const r = reports[id],
    last = r.versions.length - 1,
    at = reportShown.get(id) ?? last,
    version = r.versions[at]
  return `<section class="workspace"><header class="reportBar">${btn('back', icon('back'), 'square', '뒤로')}<h1 class="grow">${esc(r.title)}</h1><div class="reportTools">${segment('글자 크기', Object.entries(sizeNames).map(([k, name]) => ['reportSize:' + k, name, k === reportSize]))}${segment('버전 기록', r.versions.map((_, i) => [`reportVersion:${i}:${id}`, `v${i + 1}${i === last ? ' 현재' : ''}`, i === at]))}</div></header><main><article class="report" data-size="${reportSize}"><div class="reportHead">${r.goal == null ? '' : btn('goal:' + r.goal, '목표 · ' + goals[r.goal].title, 'reportPath')}<h2>${esc(r.summary)}</h2><div class="reportMeta">${portrait(r.a)}<b>${names[r.a]}</b><span>업데이트 ${version.at}</span><span>v${at + 1}</span><span>읽는 시간 ${readingMinutes(version.body)}분</span></div></div>${version.body.map(([kind, ...values]) => reportBlocks[kind](...values)).join('')}</article></main></section>`
}
const pictureOf = (file, alt = '') => (file.src ? `<img src="${demoAsset(file.src)}" alt="${esc(alt)}">` : icon('file'))
function pictureScreen({ id, at }) {
  const { a, run, files: pictures } = pictureRuns[id],
    file = pictures[at],
    step = (to, k, label) =>
      `<button type="button" data-do="picture:${to}" data-step="${k}" class="pictureStep" aria-label="${label}" ${pictures[to] ? '' : 'disabled'}>${icon(k)}</button>`
  const lost = `<div class="pictureLost" role="alert"><span class="lostMark">${icon('file')}${icon('lost')}</span><strong>그림을 찾을 수 없음</strong><span>${esc(file.name)}</span><div>${btn('retryPicture', icon('retry') + '다시 시도', 'primary')}${at ? btn('picture:' + (at - 1), '이전 그림 보기') : ''}</div></div>`
  const about = `<small>${names[a]} 작업 결과 · ${run} · 그림 ${pictures.length}장</small>`,
    title = `<h1>${esc(file.name)}</h1>`,
    save = (cls, mark = '') => file.src ? `<a class="${cls}" href="${demoAsset(file.src)}" download="${esc(file.name)}">${mark}파일 받기</a>` : ''
  const head = mobile.matches
    ? `<header class="pictureHead">${btn('back', icon('back'), 'square', '뒤로')}<div class="grow">${about}${title}</div>${save('pictureSave')}</header>`
    : `<header class="deskFileHead">${about}${title}<small class="deskMeta">${file.src ? `${file.size} KB · PNG` : '찾을 수 없음'}</small><div class="actions">${save('', icon('download')) || `<button type="button" disabled>${icon('download')}파일 받기</button>`}</div>${btn('back', icon('close'), 'square', '닫기')}</header>`
  return `<section class="workspace">${head}<main class="pictureMain"><div class="pictureStage" tabindex="-1" role="group" aria-label="${esc(file.name)}"><div class="pictureBar"><b>${at + 1} / ${pictures.length}</b><span class="cut">${esc(file.name)}</span></div><div class="pictureView">${step(at - 1, 'back', '이전 그림')}<div class="picturePaper">${file.src ? pictureOf(file, file.name) : lost}</div>${step(at + 1, 'next', '다음 그림')}</div><div class="pictureStrip">${pictures.map((f, i) => `<button type="button" data-do="picture:${i}" aria-label="${esc(f.name)}" ${i === at ? 'aria-current="true"' : ''}>${pictureOf(f)}</button>`).join('')}</div></div></main></section>`
}
// The cards in an agent's conversation that open its reports and its runs' pictures.
const artifactCard = (key, k, title, line) =>
  btn('go:' + key, `<span class="head">${icon(k)}<span class="grow cut">${esc(title)}</span><small>${esc(line)}</small>${icon('next')}</span>`, 'fileCard')
const artifacts = (a) =>
  reports.filter((r) => r.a === a).map((r) => artifactCard('report/' + r.id, 'feed', r.summary, '보고서')).join('') +
  pictureRuns.filter((r) => r.a === a).map((r) => artifactCard(`picture/${r.id}/0`, 'desk', r.run, `그림 ${r.files.length}장`)).join('')
function movePicture(at) {
  const { files: pictures } = pictureRuns[current.id]
  if (pictures[at]) go(`picture/${current.id}/${at}`)
}
// Drawing a page replaces every control, so a step gives its control the focus back and leaving gives it to the opener.
function pictureFocus(route) {
  const shown = route.page === 'picture'
  if (shown)
    (host.querySelector(`[data-step="${pictureStep}"]:not(:disabled)`) ?? host.querySelector('.pictureStage')).focus({ preventScroll: true })
  else if (pictureSeen != null) host.querySelector(`[data-do^="go:picture/${pictureSeen}/"]`)?.focus({ preventScroll: true })
  pictureStep = ''
  pictureSeen = shown ? route.id : null
}
document.addEventListener('keydown', (e) => {
  if (current?.page !== 'picture' || document.querySelector('dialog[open]') || e.target.closest('input, textarea')) return
  if (e.key === 'Escape') back()
  else if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
    pictureStep = e.key === 'ArrowLeft' ? 'back' : 'next'
    movePicture(current.at + (e.key === 'ArrowLeft' ? -1 : 1))
  } else return
  e.preventDefault()
})
// A sideways swipe steps between pictures. One that starts at the left edge belongs to Back.
let pictureTouch = null
document.addEventListener('touchstart', (e) => {
  const [touch] = e.touches
  pictureTouch = e.touches.length === 1 && touch.clientX > 32 && e.target.closest('.pictureStage') ? touch : null
})
document.addEventListener('touchend', (e) => {
  const from = pictureTouch,
    to = e.changedTouches[0]
  pictureTouch = null
  if (!from || current.page !== 'picture') return
  const dx = to.clientX - from.clientX
  if (Math.abs(dx) > 48 && Math.abs(dx) > Math.abs(to.clientY - from.clientY)) movePicture(current.at + (dx < 0 ? 1 : -1))
})
