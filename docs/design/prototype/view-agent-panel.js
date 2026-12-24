// What an agent's side panel shows for its activity and its experiment notes. The panel's frame, head and way back
// belong to view-agent.js. `subs` are the routes of these views below the agent's own.
const agentRecords = (() => {
  const verdicts = { open: '진행 중', kept: '유지', dropped: '버림' }
  // A record is a finished goal or a question the agent asked, dated by its last change.
  const records = [
    { a: 0, day: '12월 15일', time: '16:20', title: '겨울호 발행 승인', state: 'pending', word: '결정 필요' },
    { a: 0, day: '12월 15일', time: '11:05', title: '교정 의견 분류', state: 'active', word: '진행 중', line: '본문과 사진 설명을 나누는 중' },
    { a: 0, day: '12월 15일', time: '09:40', title: '배편 시간 확인', state: 'done', word: '완료', line: '첫 배는 오전 7시 30분에 떠남' },
    { a: 0, day: '12월 11일', time: '18:10', title: '가을호 정오표 정리', state: 'done', word: '완료', line: '고친 곳 네 군데를 한 장에 모음', past: true },
  ]
  const notes = [
    { a: 0, idea: '목차 자동 생성', expected: '누락된 제목 0개', verdict: 'open', opened: '12월 14일 17:00', updated: '12월 14일 17:00', tries: [] },
    {
      a: 0,
      idea: '주간 묶음 발송',
      expected: '미확인 공지 0건',
      verdict: 'dropped',
      opened: '12월 12일 17:00',
      updated: '12월 12일 18:00',
      tries: [{ at: '12월 12일 17:45', method: '월요일 일괄 발송', measured: '미확인 공지 3건', source: '파일 · weekly.csv · row-2' }],
    },
    {
      a: 0,
      idea: '이미지 크기 줄이기',
      expected: '첫 화면 2초 이내',
      verdict: 'kept',
      opened: '12월 10일 17:00',
      updated: '12월 10일 21:00',
      tries: [
        { at: '12월 10일 17:10', method: '해상도 절반으로 축소', measured: '첫 화면 3초', source: '도구 결과 · 첫 번째 측정 · load' },
        { at: '12월 10일 20:50', method: '원본 해상도로 압축', measured: '첫 화면 2초', changed: '새 압축 방식 지원', source: '도구 결과 · 두 번째 측정 · load' },
      ],
    },
  ]
  let scope = 'week'
  const press = (command, label, cls, extra = '') =>
    `<button type="button" class="${cls}" data-panel="${command}"${extra}>${label}</button>`

  function activity(a) {
    const open = goals.filter((g) => g.a === a),
      mine = records.filter((r) => r.a === a),
      seen = mine.filter((r) => scope === 'all' || !r.past)
    const choice = (key, label) => press('scope:' + key, label, '', ` aria-pressed="${scope === key}"`)
    return `<section class="side-activity">
      <div class="activity-head">${portrait(a)}<h3>${names[a]}의 활동</h3>${mine.length ? `<div class="activity-scope" role="group" aria-label="기간">${choice('week', '이번 주')}${choice('all', '전체')}</div>` : ''}</div>
      ${open.length ? `<ul class="activity-goals" aria-label="목표">${open.map((g) => `<li>${btn('goal:' + g.id, `${portrait(a)}<span class="activity-text"><span class="activity-who"><strong>${names[a]}</strong> 목표를 진행 중</span><span class="activity-target">${icon('goal')}<span class="title">${esc(g.title)}</span><span class="activity-when">16:20</span></span><span class="activity-latest">${esc(g.status)}</span></span>`, 'activity-goal')}</li>`).join('')}</ul>` : ''}
      ${mine.length ? `<section class="activity-records"><h4>${scope === 'week' ? '이번 주 기록' : '전체 기록'}</h4>${seen.length ? `<ol>${seen.map((r) => `<li class="is-${r.state}"><span class="activity-clock">${r.time}</span><span class="activity-mark" aria-hidden="true">${r.state === 'done' ? icon('check') : ''}</span><span class="activity-record"><strong>${esc(r.title)}</strong><span>${[r.day, r.word, r.line].filter(Boolean).map(esc).join(' · ')}</span></span></li>`).join('')}</ol>` : '<p>없음</p>'}</section>` : ''}
      ${open.length || mine.length ? '' : '<p class="note-empty">없음</p>'}
    </section>`
  }
  const pill = (n) => `<span class="note-verdict is-${n.verdict}">${verdicts[n.verdict]}</span>`
  const times = (n) => `작성 ${n.opened} · 갱신 ${n.updated}`

  function notebook(a) {
    const mine = notes.filter((n) => n.a === a)
    if (!mine.length) return '<p class="note-empty">기록 없음</p>'
    const counts = Object.entries(verdicts).flatMap(([key, word]) => {
      const n = mine.filter((note) => note.verdict === key).length
      return n ? [`${word} ${n}`] : []
    })
    return `<div class="note-list"><p class="note-count">${[mine.length + '개', ...counts].join(' · ')}</p><ul aria-label="실험 노트">${mine.map((n) => `<li>${btn('go:talk/' + a + '/note' + notes.indexOf(n), `<strong>${esc(n.idea)}</strong><span class="note-times">${times(n)}</span>${pill(n)}`, 'note-row')}</li>`).join('')}</ul></div>`
  }
  function note(id) {
    const n = notes[id]
    return `<article class="note-page">
      <h3>${esc(n.idea)}</h3><p class="note-meta">${pill(n)}<span class="note-times">${times(n)} · ${names[n.a]}</span></p>
      <h4>기대 결과</h4><p><strong>${esc(n.expected)}</strong></p>
      <h4>시도</h4>${n.tries.length ? `<ol aria-label="시도">${n.tries.map((t) => `<li><span class="note-times">${t.at}</span><strong>${esc(t.method)}</strong>${t.changed ? `<span>재시도 이유 · ${esc(t.changed)}</span>` : ''}<span>${esc(t.measured)}</span><span class="note-times">${esc(t.source)}</span></li>`).join('')}</ol>` : '<p class="note-none">시도 없음</p>'}
      <div class="note-actions">${n.verdict === 'open' ? '' : press('ask:' + id + ':다시 열어 줘', '다시 열기', 'note-reopen')}${n.verdict === 'dropped' ? '' : press('ask:' + id + ':버려 줘', '버리기', 'note-drop')}</div>
    </article>`
  }
  const subs = ['activity', 'notebook', ...notes.map((_, i) => 'note' + i)]
  const title = (sub) => (subs.includes(sub) ? (sub === 'activity' ? '활동' : '실험 노트') : undefined)
  function view(a, sub) {
    if (sub === 'activity') return activity(a)
    const id = sub.slice('note'.length)
    return notes[id]?.a === a ? note(id) : notebook(a)
  }
  function count(a) {
    const n = notes.filter((note) => note.a === a).length
    return n ? n + '개' : '없음'
  }
  document.addEventListener('click', (e) => {
    const command = e.target.closest('[data-panel]')?.dataset.panel
    if (!command) return
    const [kind, value, request] = command.split(':')
    if (kind === 'scope') {
      scope = value
      refresh()
      return host.querySelector(`[data-panel="${command}"]`).focus({ preventScroll: true })
    }
    // Drop and reopen write a request into the agent's field. The person sends it.
    const { a, idea } = notes[value]
    drafts['agent:' + a] = `실험 노트에서 「${idea}」 항목을 ${request}.`
    if (mobile.matches) return go('talk/' + a)
    refresh()
    host.querySelector('#send textarea').focus({ preventScroll: true })
  })
  return { subs, title, view, count }
})()
