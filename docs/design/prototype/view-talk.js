let agent = 0,
  pinned = false,
  target = null
const oneShotGoals = new Map(),
  replyTargets = new Map()
const replyKey = () => (current?.page === 'goal' ? 'goal:' + current.id : composerKey())
// Reply sits beside the time at its size, so a long thread is not ruled by repeated controls.
const replyMark = () => btn('replyTo', '답장', 'reply-mark')
const replyChip = (key) =>
  replyTargets.has(key) ? btn('unreply', '답장 · ' + esc(replyTargets.get(key)) + icon('close'), 'reply-chip') : ''
const attachments = {},
  drafts = {}
function composerKey(route = current) {
  return route?.page === 'talk' && /^\d+$/.test(route.sub)
    ? 'run:' + route.sub
    : 'agent:' + (route?.page === 'talk' ? route.id : agent)
}
function composerAttachments(route = current) {
  const k = composerKey(route)
  return (attachments[k] ||= [])
}
function chooseNote(label) {
  composerAttachments().push(label)
  back()
}
function references(k) {
  return k === 'attach'
    ? files.map((f) => btn('attach:' + f.id, fileLabel(f), 'row')).join('')
    : goals
        .filter((g) => g.a === agent)
        .map((g) => btn('assign:' + g.id, icon('goal') + g.title, 'row'))
        .join('')
}
const messages = agents.map(() => [])
// A to-do under its agent's words is outlined on the page. One with something prepared stands on its own raised card.
const taskRow = (t, i) =>
  t.kind === 'todo'
    ? `<div id="task${i}" class="task own ${t.link ? 'primary' : ''} ${t.done ? 'done' : ''}">${check(t, i)}<div class="grow"><strong>${esc(t.title)}</strong>${t.link ? `<small>${esc(t.note)}</small>` : ''}</div>${t.due ? `<small class="${t.due === '오늘' ? 'orange' : ''}">${t.due}</small>` : ''}${portrait(t.a)}</div>`
    : `<div id="task${i}" class="task own primary goal ${t.done ? 'done' : ''}"><span class="goalmark">${icon('goal')}</span><div class="grow"><strong>${esc(t.title)}</strong><small>${esc(t.note)}</small></div></div>`
function askCard(t, i) {
  const note = t.note ? `<span>${esc(t.note)}</span>` : ''
  return t.done
    ? `<div id="task${i}" class="ask settled">${icon('check')}<div><strong>${esc(t.title)}</strong>${t.kind === 'ask' ? note : ''}<small>${esc(t.done)}</small></div></div>`
    : `<div id="task${i}" class="ask ${t.kind}"><small>${askWord[t.kind]} · ${names[t.a]} · ${t.goal}</small><strong>${esc(t.title)}</strong>${t.kind === 'approve' ? note : ''}<div class="options">${decisions(t, i)}</div>${t.kind === 'approve' ? '' : note}</div>`
}
const monitorCard = (m) =>
  btn(
    `go:talk/${m.a}/monitor`,
    `<span class="tile">${icon('activity')}</span><span class="grow"><strong>${esc(m.name)}</strong><span>${esc(m.line)}</span></span>${icon('next')}`,
    'monitorCard',
  )
function monitorPage(a) {
  const m = monitors.find((m) => m.a === a)
  return `<div class="page recipe"><small>모니터 · ${m.state}</small><h2>${esc(m.name)}</h2><p>${esc(m.when)}</p><h3>실행 기록</h3>${m.history.map(([at, value]) => `<div class="row"><span class="grow">${at}</span><small>${value}</small></div>`).join('')}</div>`
}
function conversation() {
  const w = waiting(agent)
  const mine = tasks.map((t, i) => [t, i]).filter(([t]) => t.a === agent)
  const draw = (asks, as) => mine.filter(([t]) => Boolean(askWord[t.kind]) === asks).map(([t, i]) => as(t, i)).join('')
  return `<div class="page chat"><div class="wait">${btn('wait', `${names[agent]}${[1, 4].includes(agent) ? '이' : '가'} 기다리는 것 ${w.length}<span class="grow cut">${esc(w[0]?.title)}</span>${icon('down')}`, 'row')}${pinned ? w.map((t) => btn('jump:' + tasks.indexOf(t), esc(t.title), 'row')).join('') : ''}</div>
    <div class="date">오늘 · 12월 15일</div><div class="mine">${agents[agent][1]} 어디까지 됐어?</div>
    <div class="turn"><div class="by">${portrait(agent)}<b>${names[agent]}</b><small>16:20</small>${replyMark()}<i class="grow"></i>${btn('cite', '인용', 'subtle')}</div><p>${agents[agent][2]}</p>
    ${results
      .filter((r) => r.a === agent)
      .map(({ file }) =>
        btn(
          'file:' + file,
          `${fileHead(files[file])}${preview(files[file])}`,
          'fileCard',
        ),
      )
      .join('')}
    ${monitors.filter((m) => m.a === agent).map(monitorCard).join('')}
    <div class="tasks">${draw(false, taskRow)}</div>${draw(true, askCard)}</div>
    ${messages[agent].map(message).join('')}</div>`
}
function composer(route = current) {
  const key = composerKey(route),
    chosen = oneShotGoals.get(key),
    chips = composerAttachments(route)
  return `<div class="dock"><form id="send" class="composer glass"><div class="chips">${replyChip(key)}${chosen ? btn('unassign', '보낼 곳 · ' + chosen.title + icon('close')) : ''}${chips.map((s, i) => btn('detach:' + i, esc(s) + icon('close'))).join('')}</div><div class="field">${btn('attachList', icon('plus'), 'square', '파일 추가')}${btn('assignList', icon('goal'), 'square', '목표 지정')}<textarea name="msg" rows="1" placeholder="${names[agent]}에게 메시지" required>${esc(drafts[key] || '')}</textarea><button class="primary send" aria-label="보내기">${icon('send')}</button></div></form></div>`
}
