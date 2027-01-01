let expanded = -1,
  grouped = false
const askWord = { ask: '질문', approve: '승인' }
const waiting = (a) => tasks.filter((t) => t.a === a && t.kind !== 'work' && !t.done)
function check(t, i) {
  const ask = askWord[t.kind]
  return btn(
    `${ask ? 'expand' : 'check'}:${i}`,
    t.kind === 'approve' && !t.done
      ? icon('lock')
      : `<span class="circle ${t.done ? 'checked' : ask ? 'dashed' : ''}">${t.done ? '✓' : ask ? '?' : ''}</span>`,
    'square',
    ask ? '결정 보기' : '완료 전환',
  )
}
function decisions(t, i) {
  if (t.done) return `<b>${esc(t.done)}</b>`
  if (t.options?.length === 0)
    return `<form class="inline own" data-i="${i}"><input name="answer" aria-label="답 달기" placeholder="답 달기" autocomplete="off" required><button>답하기</button></form>`
  return (t.options || ['승인', '거절'])
    .map((s, j) => btn(`answer:${i}:${j}`, s, j ? 'subtle' : 'primary'))
    .join('')
}
function todoRow(t) {
  const i = tasks.indexOf(t),
    open = expanded === i
  return `<div class="item ${open ? 'open' : ''} ${t.done ? 'done' : ''}"><div class="inline">${t.kind === 'work' ? icon('activity') : check(t, i)}
    ${btn('expand:' + i, `<span class="grow cut">${esc(t.title)}</span>${askWord[t.kind] ? `<small>${askWord[t.kind]}</small>` : ''}<small class="${t.due === '오늘' ? 'orange' : ''}">${t.due || ''}</small>${t.goal ? `<small class="tag">${t.goal}</small>` : ''}${portrait(t.a)}`, 'todoLine')}</div>
    ${open ? `<div class="memo">${esc(t.note)}${askWord[t.kind] ? `<div class="options">${decisions(t, i)}</div>` : ''}<div class="actions">${by(t.a)}<span class="grow"></span>${t.link ? btn('go:' + t.link, '원본') : ''}${btn('jump:' + i, names[t.a] + (t.a === 1 || t.a === 4 ? '과' : '와') + ' 대화')}</div></div>` : ''}</div>`
}
function todo() {
  const mine = tasks.filter((t) => !t.done && t.kind !== 'work'),
    done = tasks.filter((t) => t.done)
  const group = (t) => (grouped ? t.goal || '목표 없음' : t.when || (t.kind === 'todo' ? '나중' : '오늘'))
  const groups = (grouped ? [...new Set(mine.map(group))] : ['오늘', '이번 주', '나중']).filter((g) =>
    mine.some((t) => group(t) === g),
  )
  return `<div class="page todos">${connectionBanner()}<form class="inline quick" id="add"><input required name="title" placeholder="새 할 일" autocomplete="off"><select name="agent" aria-label="담당"><option value="">담당</option>${names.map((n, i) => `<option value="${i}">${n}</option>`).join('')}</select><button aria-label="추가">${icon('plus')}</button></form>
    <div class="inline"><h2>내 할 일</h2><small class="grow">${mine.length}</small><div class="filters">${['날짜', '목표'].map((s, i) => btn('group:' + i, s, i === +grouped ? 'active' : '')).join('')}</div></div>
    ${groups
      .map(
        (g) =>
          `<h4 class="${g === '오늘' ? 'orange' : ''}">${g}</h4>` +
          mine
            .filter((t) => group(t) === g)
            .map(todoRow)
            .join(''),
      )
      .join('')}
    <h2>에이전트가 하는 것</h2>${names
      .map((_, a) => {
        const work = tasks.filter((t) => t.a === a && t.kind === 'work')
        return work.length ? btn('talk:' + a, by(a) + icon('next'), 'owner') + work.map(todoRow).join('') : ''
      })
      .join('')}
    ${done.length ? `<details><summary>완료 ${done.length}</summary>${done.map(todoRow).join('')}</details>` : ''}</div>`
}
function answer(i, j) {
  finish(i, tasks[i].options?.[j] || ['승인', '거절'][j])
}
function finish(i, words) {
  const t = tasks[i]
  t.done = words
  if (t.run) t.run.history[t.run.history.indexOf(t.record)] = t.record.replace('승인 대기', t.done)
  expanded = -1
  notify(t.done)
}
