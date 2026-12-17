let agent = 0,
  pinned = false,
  target = null
const oneShotGoals = new Map()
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
function conversation() {
  const w = waiting(agent)
  return `<div class="page chat"><div class="wait glass">${btn('wait', `${names[agent]}${[1, 4].includes(agent) ? '이' : '가'} 기다리는 것 ${w.length}<span class="grow cut">${esc(w[0]?.title)}</span>${icon('down')}`, 'row')}${pinned ? w.map((t) => btn('jump:' + tasks.indexOf(t), esc(t.title), 'row')).join('') : ''}</div>
    <div class="date">오늘 · 12월 15일</div><div class="mine">${agents[agent][1]} 어디까지 됐어?</div>
    <div class="turn"><div class="by">${portrait(agent)}<b>${names[agent]}</b><small class="grow">16:20</small>${btn('cite', '인용', 'subtle')}</div><p>${agents[agent][2]}</p>
    ${results
      .filter((r) => r.a === agent)
      .map(({ file }) =>
        btn(
          'file:' + file,
          `<small>${files[file].name} · ${files[file].type}</small>${preview(files[file])}`,
          'card result',
        ),
      )
      .join('')}
    ${tasks.map((t, i) => (t.a === agent ? `<div id="task${i}" class="task ${t.done ? '' : 'glass'}">${t.kind === 'todo' ? check(t, i) : ''}<div class="row"><div class="grow">${esc(t.title)}<small>${esc(t.note)}</small></div></div><div class="actions">${['approve', 'ask'].includes(t.kind) ? decisions(t, i) : t.done || ''}</div></div>` : '')).join('')}</div>
    ${messages[agent].map(message).join('')}</div>`
}
function composer(route = current) {
  const key = composerKey(route),
    chosen = oneShotGoals.get(key),
    chips = composerAttachments(route)
  return `<div class="dock"><form id="send" class="composer glass"><div class="chips">${chosen ? btn('unassign', '보낼 곳 · ' + chosen.title + icon('close')) : ''}${chips.map((s, i) => btn('detach:' + i, esc(s) + icon('close'))).join('')}</div><textarea name="msg" placeholder="${names[agent]}에게 메시지" required>${esc(drafts[key] || '')}</textarea><div class="inline">${btn('attachList', icon('plus'), 'square', '파일 추가')}${btn('assignList', icon('goal') + '목표 지정', 'subtle')}<span class="grow"></span><button class="primary send" aria-label="보내기">${icon('send')}</button></div></form></div>`
}
