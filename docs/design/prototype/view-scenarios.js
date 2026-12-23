function illustration(i) {
  const [bg, c] = palettes[i % 6]
  const shapes = [
    `<circle r="37" fill="#fff"/><path d="M0-28L10 2 0 28-10-2Z" fill="#ff8759"/><path d="M0 28L10 2-10-2Z"/>`,
    `<rect x="-40" y="-30" width="80" height="60" rx="7" fill="white"/><path d="M-40-20H40M-24 18V6M-8 18V-4M8 18V3M24 18V-12" stroke="${c}" stroke-width="9"/>`,
    `<path d="M-43-30L-16-22 15-31 43-21V35L15 26-16 35-43 25Z" fill="white"/><path d="M-16-22V35M15-31V26" stroke="${bg}" stroke-width="4"/><path d="M3 16Q-33-29 3-29T3 16"/><circle cx="3" cy="-13" r="7" fill="white"/>`,
    `<rect x="-39" y="-33" width="78" height="66" rx="9" fill="white"/><path d="M-40-10H40M-22-40V-23M22-40V-23M-15 8L-5 18 16-2" stroke="${c}" stroke-width="7" fill="none"/>`,
    `<circle r="31" cx="-9" cy="-6" fill="white" stroke="${c}" stroke-width="7"/><path d="M14 16l19 19" stroke="${c}" stroke-width="13"/><path d="M-24-8h30m-30 10h20" stroke="${c}" stroke-width="4"/>`,
    `<rect x="-43" y="-30" width="86" height="60" rx="7" fill="white"/><path d="M-43-28L0 4 43-28" stroke="${c}" fill="none" stroke-width="6"/><circle cx="37" cy="-27" r="14" fill="#ff754e"/>`,
  ]
  return `<svg class="art" viewBox="0 0 260 130" aria-hidden="true" preserveAspectRatio="xMidYMid slice"><rect width="260" height="130" fill="${bg}"/><g fill="${c}"><ellipse cx="132" cy="105" rx="57" ry="7" opacity=".14"/><path d="M58 35l3 9 9 3-9 3-3 9-3-9-9-3 9-3zm142 37 4 12 12 4-12 4-4 12-4-12-12-4 12-4z"/><circle cx="192" cy="28" r="5"/><g transform="translate(130 64) rotate(${i % 2 ? 9 : -10})">${shapes[i % 6]}</g></g></svg>`
}
const kits = [
  [1, '제작비를 항목별로 더해 주간 합계를 냅니다.', '제작비 계산기로 지난주 정산을 마쳤어요.'],
  [0, '관심사에 맞는 아침 기사를 고릅니다.', '겨울호 기사 선별 기록과 구독 목록이 있어요.'],
  [4, '설문 응답을 주제별로 묶어 순위를 냅니다.', '설문 분류 키트로 86건을 정리했어요.'],
  [5, '원고의 시각과 동선을 대조합니다.', '겨울호 교정본에 첫차 시간을 기록했어요.'],
  [2, '취재 노트로 내일 걸을 길을 정리합니다.', '취재 지도에 해송 숲 우회로를 남겼어요.'],
]
const runs = []
function sample(r) {
  const v = latest(files[1]),
    details = rows(v)
      .slice(1)
      .map(([name, , cost]) => name + ' ' + won(+cost))
  const result = [
    () => [...(/합계만|총액만/.test(r.steps.join(' ')) ? [] : details), '합계 ' + won(amount(v))].join(' · '),
    () =>
      articles
        .filter((a) => a.day === '오늘')
        .slice(0, 2)
        .map((a) => a.title)
        .join('\n'),
    () => latest(files[6]).split('\n')[1],
    () => latest(files[0]).split('\n').slice(1, 3).join('\n'),
    () => latest(files[5]).split('\n')[1],
  ]
  return result[r.kit]()
}
function createRun(r, a, date, ref, repeat = false) {
  const id = runs.length,
    ask = r.kit === 1 && date === '지금'
  runs.push({
    id,
    a,
    date,
    recipe: r.id,
    ref,
    repeat,
    ask,
    log: [{ incoming: true, text: ask ? '오늘은 어떤 주제의 기사를 골라 볼까요?' : sample(r) }],
  })
  r.runs.unshift(id)
  return id
}
recipes.forEach((r, i) => {
  const [art, description, why] = kits[i]
  Object.assign(r, {
    kit: i,
    art,
    description,
    why,
    mine: i === 4,
    runs: [],
    steps: [r.input + ' 읽기', r.output + ' 만들기'],
  })
  createRun(
    r,
    r.a,
    r.history[0].split(' · ')[0],
    cards.push({ ...item('scenario/' + i), route: 'scenario/' + i }) - 1,
  )
})
let query = '',
  picker = false,
  repeatRun = false,
  studioMode = 0,
  draft = null
const scenarioRow = (r) =>
  `<li>${btn('go:scenario/' + r.id, portrait(r.a) + `<span class="scenario-lines"><strong>${esc(r.name)}</strong><small>${esc(r.input)}</small></span>` + icon('next'), 'scenario-row')}</li>`
function gallery() {
  return (
    [true, false]
      .map((mine) => {
        const entries = recipes.filter(
          (r) => !!r.mine === mine && (r.name + ' ' + r.input + ' ' + r.description).toLowerCase().includes(query.trim().toLowerCase()),
        )
        if (entries.length)
          return `<section class="scenario-group"><h3>${mine ? '내 시나리오' : '공식'}<small>${entries.length}</small></h3><ul class="scenario-list">${entries.map(scenarioRow).join('')}</ul></section>`
        return mine && !query
          ? `<p class="scenario-empty framed"><span class="scenario-mark">${icon('scenario')}</span>저장한 시나리오 없음</p>`
          : ''
      })
      .join('') || `<p class="scenario-empty"><span class="scenario-mark">${icon('search')}</span>결과 없음<button type="button" id="recipeClear">검색어 지우기</button></p>`
  )
}
document.addEventListener('click', ({ target }) => {
  if (target.id !== 'recipeClear') return
  query = $('#recipeSearch').value = ''
  $('#gallery').innerHTML = gallery()
  $('#recipeSearch').focus()
})
function scenarios(id) {
  if (id == null)
    return `<div class="page scenario"><div class="searchbox">${icon('search')}<input id="recipeSearch" placeholder="시나리오 검색" value="${esc(query)}"></div><div id="gallery">${gallery()}</div></div>`
  const r = recipes[id],
    order = [r.a, ...recent.filter((a) => a !== r.a)]
  return `<div class="page recipe"><small>${r.mine ? '내 시나리오' : '공식'}</small><h2>${esc(r.name)}</h2><p>${esc(r.description)}</p>${bar('scenario/' + id)}<h3>결과 예시</h3><p class="sample">${esc(sample(r))}</p><h3>필요한 재료</h3><p>${esc(r.input)}</p><h3>추천 에이전트</h3><div class="inline">${portrait(r.a)}<div><strong>${names[r.a]}</strong><small>${r.why}</small></div></div>
 <div class="actions launch">${btn('choose', '대화로 시작', 'primary')}${btn('repeat', `반복 실행 · ${esc(r.time)}`, repeatRun ? 'active' : '')}</div>${picker ? `<h3>에이전트 선택</h3>${faces('execute', order)}` : ''}
 <h3>실행 기록</h3>${
   r.runs
     .map((i) => {
       const u = runs[i]
       return btn(
         `go:talk/${u.a}/${i}`,
         by(u.a) +
           `<span class="grow cut">${esc(u.log[0].text)}</span><small>${u.date}${u.repeat ? ' · 반복' : ''}</small>`,
         'row',
       )
     })
     .join('') || '<p>기록 없음</p>'
 }
 <div class="actions">${btn('duplicate:' + id, '복제해 고치기')}${r.mine ? btn('review:' + id, r.review ? '리뷰 요청됨' : '공식 등록 리뷰 요청') : ''}</div></div>`
}
function startRun(a) {
  const r = recipes[current.id],
    id = createRun(r, a, '지금', cards.push(reference(current.key)) - 1, repeatRun)
  remember(a)
  go(`talk/${a}/${id}`)
}
function runChat(run) {
  return `<div class="page chat">${card(run.ref)}${run.repeat ? `<small>반복 · ${esc(recipes[run.recipe].time)}</small>` : ''}${run.log.map(message).join('')}</div>`
}
function newDraft(title, base) {
  const kit =
      base?.kit ??
      (/기사|피드/.test(title)
        ? 1
        : /설문/.test(title)
          ? 2
          : /교정|원고/.test(title)
            ? 3
            : /취재|동선/.test(title)
              ? 4
              : 0),
    r = base || recipes[kit]
  draft = {
    ...r,
    name: title,
    steps: [...r.steps],
    history: [],
    runs: [],
    mine: true,
    review: false,
    changes: [],
    prompt: title,
    result: '',
  }
  if (!base) {
    draft.time = title.match(/(?:매주 )?[월화수목금토일]요일|매일(?: \d+:\d+)?/)?.[0] || r.time
    if (/합계만|총액만/.test(title)) draft.steps[1] = '합계만 표시'
  }
}
function revise(text) {
  draft.changes.push({ prompt: draft.prompt, time: draft.time, steps: [...draft.steps] })
  draft.prompt = text
  const time = text.match(/(?:매주 )?[월화수목금토일]요일|매일(?: \d+:\d+)?|응답 도착/)?.[0]
  if (time) draft.time = time
  if (/합계만|총액만/.test(text)) draft.steps[1] = '합계만 표시'
  else if (/항목별|상세 내역/.test(text)) draft.steps[1] = '항목별 금액과 합계 표시'
  else if (!time) draft.steps[1] = text
  draft.result = ''
}
function studioLog(d) {
  const turns = [...d.changes, { prompt: d.prompt, time: d.time, steps: d.steps }]
  return turns
    .map((turn, i) => {
      const prev = turns[i - 1]
      const highlight = (text, old) =>
        prev && text !== old ? `<mark class="revision">${esc(text)}</mark>` : esc(text)
      return `<div class="mine">${esc(turn.prompt)}</div><div class="studioReply">${by(d.a)}<p>실행 조건 · ${highlight(turn.time, prev?.time)}</p><ol>${turn.steps.map((s, j) => `<li>${highlight(s, prev?.steps[j])}</li>`).join('')}</ol></div>`
    })
    .join('')
}
function studio() {
  const tabs = `<div class="filters">${['A안 대화형', 'B안 단계 목록', 'C안 둘 나란히'].map((s, i) => btn('style:' + i, s, i === studioMode ? 'active' : '')).join('')}</div>`
  if (!draft)
    return `<div class="page studio">${tabs}<h3>문장으로 시작</h3><form id="idea"><input name="idea" required placeholder="매주 금요일 정산 요약"><button class="primary">단계 초안 만들기</button></form></div>`
  const d = draft,
    chat = `<div class="studioChat"><div class="studioLog" aria-live="polite">${studioLog(d)}</div><form id="revise" class="inline"><input required name="edit" placeholder="합계만 보여 줘"><button class="primary send" aria-label="전송">${icon('send')}</button></form></div>`,
    steps = `<div class="stepEditor"><label>실행 조건<input data-step="time" value="${esc(d.time)}"></label>${d.steps.map((s, i) => `<label>${i + 1}. ${['재료', '결과'][i]}<input data-step="${i}" value="${esc(s)}"></label>`).join('')}</div>`
  return `<div class="page studio">${tabs}${studioMode === 1 ? `<h3>${esc(d.name)}</h3>` : ''}<div class="editors ${studioMode === 2 ? 'both' : ''}">${studioMode !== 1 ? chat : ''}${studioMode !== 0 ? steps : ''}</div>${btn('test', '시험 실행', 'primary')}<div id="trial">${d.result ? `<h3>시험 결과</h3><small>실행 조건 · ${esc(d.time)}</small><small>${esc(d.steps.join(' › '))}</small><p class="sample">${esc(d.result)}</p>${btn('publish', '내 시나리오로 저장', 'primary')}` : ''}</div></div>`
}
function publish() {
  draft.id = recipes.length
  draft.description = draft.steps.join(' · ')
  draft.input = draft.steps[0].replace(/ 읽기$/, '')
  recipes.push(draft)
  draft = null
  query = ''
  go('scenario')
  $('#gallery .scenario-group li:last-child')?.scrollIntoView({ block: 'nearest' })
  notify('내 시나리오에 저장됨')
}
