paths.panel = 'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2ZM15 3v18'
const panelButton = (a) => btn('panel:' + a, icon('panel'), 'square', names[a] + ' 상태')
const stateSection = (title, rows) =>
  rows.length ? `<section class="state-group"><h3>${title}</h3><div>${rows.join('')}</div></section>` : ''
const stateLine = (text) => (text ? [`<div class="set-row">${setLines(esc(text))}</div>`] : [])
const goalRow = (g, sub) => btn('goal:' + g.id, setLines(g.title, sub) + icon('next'), 'set-row')
// What stands beside the chat on a desktop and is a page of its own on a phone.
const besideChat = ['state', 'routines', ...agentRecords.subs]
const panelTitle = (sub) => (sub === 'routines' ? '반복 작업' : agentRecords.title(sub))
const routinesOf = (a) => routines.filter((r) => r.a === a)
function personCard(a) {
  const doing = agents[a][3] === '작업 중' && goals.find((g) => g.a === a)
  const now = doing ? btn('goal:' + doing.id, '진행 중 · ' + doing.title, 'state-now going') : '<div class="state-now">쉬는 중</div>'
  return `<section class="person-card"><div class="inline">${portrait(a)}<span class="grow"><strong>${names[a]}</strong><small>${agents[a][1]}</small></span></div>${now}</section>`
}
// One agent's state. A section without data is not drawn (docs/design/chat.md, Right panel).
function agentState(a) {
  const { day, lately, tastes } = agentStates[a],
    on = routinesOf(a).filter((r) => r.on).length
  return `<div class="agent-state">${[
    personCard(a),
    stateSection('오늘 World에서', stateLine(day)),
    stateSection('요즘 우리', stateLine(lately)),
    stateSection('취향', stateLine(tastes)),
    stateSection('목표', goals.filter((g) => g.a === a).map((g) => goalRow(g, goalStatus(g)))),
    stateSection('기록과 설정', [
      setLink('talk/' + a + '/activity', '활동'),
      setLink('talk/' + a + '/routines', '반복 작업', on ? '사용 중 ' + on : routinesOf(a).length ? '일시 중지됨' : '없음'),
      setLink('talk/' + a + '/notebook', '실험 노트', agentRecords.count(a)),
      setLink('settings/agents', '에이전트 설정'),
    ]),
  ].join('')}</div>`
}
function routineRow(r) {
  return `<div class="routine"><div class="set-row">${setLines(esc(r.name), r.on ? '사용 중' : '일시 중지됨')}<button type="button" role="switch" aria-checked="${r.on}" aria-label="${esc(r.name)} 사용 중" data-do="pauseRoutine:${routines.indexOf(r)}"><i class="switch ${r.on ? 'on' : ''}"></i></button></div><small>${esc(r.when)} · 만든 이 ${r.own ? names[r.a] : profileName}</small></div>`
}
function agentRoutines(a) {
  const group = (title, watch) => {
    const rows = routinesOf(a).filter((r) => !!r.watch === watch)
    return rows.length ? `<section class="routine-group"><h3>${title}</h3>${rows.map(routineRow).join('')}</section>` : ''
  }
  return `<div class="agent-state">${group('정기 실행', false) + group('모니터', true) || '<p>없음</p>'}</div>`
}
const agentPage = (a, sub) =>
  sub === 'state' ? agentState(a) : sub === 'routines' ? agentRoutines(a) : `<div class="agent-state is-record">${agentRecords.view(a, sub)}</div>`
const agentPanel = (a, sub) =>
  `<section class="agent-panel" aria-label="${agentRecords.title(sub) || names[a] + ' 상태'}"><header>${sub !== 'state' ? btn('back', icon('back'), 'square', '뒤로') : ''}<h2 class="grow">${panelTitle(sub) || names[a]}</h2>${btn(sub !== 'state' ? 'talk:' + a : 'back', icon('close'), 'square', '닫기')}</header>${agentPage(a, sub)}</section>`
