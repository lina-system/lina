paths.panel = 'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2ZM15 3v18'
const panelButton = (a) => btn('panel:' + a, icon('panel'), 'square', names[a] + ' 상태')
const stateSection = (title, rows) =>
  rows.length ? `<section class="state-group"><h3>${title}</h3><div>${rows.join('')}</div></section>` : ''
const stateLine = (text) => (text ? [`<div class="set-row">${setLines(esc(text))}</div>`] : [])
const goalRow = (g, sub) => btn('goal:' + g.id, setLines(g.title, sub) + icon('next'), 'set-row')
function routineRow(r) {
  const label = r.on ? '일시 중지' : '재개'
  const sub = [r.watch ? '모니터' : '정기 실행', r.on ? '사용 중' : '일시 중지됨'].join(' · ')
  return `<div class="set-row">${setLines(esc(r.name), `${sub}<br>${esc(r.when)}<br>만든 이 · ${r.own ? names[r.a] : profileName}`)}${btn('pauseRoutine:' + routines.indexOf(r), label, '', r.name + ' ' + label)}</div>`
}
// One agent's state. A section without data is not drawn (docs/design/chat.md, Right panel).
function agentState(a) {
  const { day, lately, tastes } = agentStates[a]
  const own = goals.filter((g) => g.a === a),
    doing = agents[a][3] === '작업 중' && own[0]
  return `<div class="agent-state">${[
    stateSection('지금 하는 일', doing ? [goalRow(doing, '진행 중')] : stateLine('쉬는 중')),
    stateSection('오늘 World에서', stateLine(day)),
    stateSection('요즘 우리', stateLine(lately)),
    stateSection('취향', stateLine(tastes)),
    stateSection('반복 작업과 모니터', routines.filter((r) => r.a === a).map(routineRow)),
    stateSection('목표', own.map((g) => goalRow(g, goalStatus(g)))),
    stateSection('기록과 설정', [setLink('settings/agents', '에이전트 설정')]),
  ].join('')}</div>`
}
const agentPanel = (a) =>
  `<section class="agent-panel" aria-label="${names[a]} 상태"><header>${portrait(a)}<h2 class="grow">${names[a]}</h2>${btn('back', icon('close'), 'square', '닫기')}</header>${agentState(a)}</section>`
