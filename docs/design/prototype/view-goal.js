Object.assign(paths, { pencil: 'M4 20l1-4.5L16.5 4a2.1 2.1 0 0 1 3 3L8 18.5zM14.5 6l3 3' })
const goalTalk = (() => {
  const sessionKey = storeKey + '.talk'
  let local = {}
  try {
    local = JSON.parse(sessionStorage.getItem(sessionKey)) || {}
  } catch {}
  const records = goals.map((g) => ({ draft: '', log: [], progress: true, open: false, ...local[g.id] }))
  const saveMessages = () => {
    try {
      sessionStorage.setItem(sessionKey, JSON.stringify(records))
    } catch {}
  }
  const hasNew = (id) => records[id].log.length > 0
  const isOpen = (id) => records[id].open
  const initial = (g) => {
    const [time, question, reply, time2, question2, reply2] = historySamples[g.id]
    return `<div class="date">12월 15일</div>${bubble(g, question)}${bubble(g, reply, time)}${bubble(g, question2)}${bubble(g, reply2, time2)}`
  }
  function bubble(g, text, time = '') {
    return time
      ? `<div class="turn"><div class="by">${portrait(g.a)}<b>${names[g.a]}</b><small>${esc(time)}</small>${replyMark()}</div><p>${esc(text)}</p></div>`
      : `<div class="mine">${esc(text)}</div>`
  }
  // One row of the card after the latest answer: a tinted mark, a title over a small line and the way in.
  const row = (mark, title, line, end = 'next') =>
    `<span class="gt-mark">${mark}</span><span class="gt-text"><strong>${title}</strong><small>${line}</small></span>${icon(end)}`
  const ring = (g) =>
    `<i class="gt-ring" style="--ink:var(--agent-${g.a});--part:${(100 * g.done) / g.steps.length}%"></i>`
  const goalLink = (g, label) =>
    btn('goal:' + g.id, row(ring(g), g.title, `${label} · ${goalStatus(g)}`), '', label + ' ' + g.title)
  const progress = (g) => {
    const obj = decision(g)
    const body = g.steps
      .map(
        (step, i) =>
          `<div class="g-step ${i < g.done ? 'passed' : ''}">${i < g.done ? icon('check') : '<i></i>'}${step}</div>`,
      )
      .join('')
    const linked = [
      ...(g.parent != null ? [goalLink(goals[g.parent], '상위 목표')] : []),
      ...goals.filter((c) => c.parent === g.id).map((c) => goalLink(c, '하위 목표')),
    ]
    return `<div class="gt-evidence"><details class="gt-progress" ${records[g.id].progress ? 'open' : ''}><summary>${row(ring(g), `진행 ${g.done}/${g.steps.length}`, esc(g.steps[g.done]), 'down')}</summary><div>${body}</div></details>${pending(g) ? btn('go:todo', row(icon(obj.kind === 'approve' ? 'lock' : 'todo'), esc(obj.title), obj.kind === 'approve' ? '할 일 · 승인 대기' : '할 일 · 답을 기다리는 질문'), 'gt-asked', '할 일 ' + obj.title) : ''}${linked.join('')}</div>${g.files.length ? `<h2>최근 결과</h2>${g.files.map((i) => btn('file:' + i, fileHead(files[i]), 'fileCard', files[i].name)).join('')}` : ''}`
  }
  let renaming = null
  // The header: the title over who talks here, the state and the start. A phone keeps the ordinary chat in the header.
  function head(g) {
    const back = btn('back', icon('back'), 'square', '뒤로')
    if (renaming === g.id)
      return `<header class="gt-header">${back}<form id="goal-rename"><input name="title" aria-label="목표 이름" value="${g.title}" autocomplete="off"><button type="submit" class="gt-save" aria-label="저장" title="저장">${icon('check')}</button><button type="button" class="gt-cancel" data-rename="" aria-label="취소" title="취소">${icon('close')}</button></form></header>`
    const ordinary = names[g.a] + ' 일반 대화'
    return `<header class="gt-header">${back}<div class="gt-title"><h1>${g.title}</h1><small>${portrait(g.a)}<span>${goalStatus(g)} · 12월 15일 시작</span></small></div><button type="button" class="square" data-rename="${g.id}" aria-label="목표 이름 바꾸기" title="목표 이름 바꾸기">${icon('pencil')}</button><details class="gt-menu"><summary aria-label="목표 메뉴" title="목표 메뉴">${icon('more')}</summary><div>${btn('talk:' + g.a, portrait(g.a) + ordinary)}</div></details>${btn('talk:' + g.a, portrait(g.a), 'gt-general', ordinary)}</header>`
  }
  document.addEventListener('click', (e) => {
    const key = e.target.closest?.('[data-rename]')?.dataset.rename
    if (key === undefined) return
    renaming = key === '' ? null : +key
    refresh()
    const field = host.querySelector('#goal-rename input')
    field?.focus()
    field?.setSelectionRange(field.value.length, field.value.length)
  })
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || e.isComposing || !e.target.closest?.('#goal-rename')) return
    renaming = null
    refresh()
  })
  // Before the shared submit handler, which draws the page again.
  document.addEventListener(
    'submit',
    (e) => {
      if (e.target.id !== 'goal-rename') return
      const title = e.target.title.value.trim()
      if (title) goals[renaming].title = esc(title)
      renaming = null
    },
    true,
  )
  // The goal's page is what the route opens. Its conversation is folded into one line above the field; open, it stands
  // beside the page on a desktop and in its place on a phone.
  function conversation(id, open = records[id].open) {
    const g = goals[id],
      rec = records[id],
      destination = g.title + '에 메시지',
      page = `<div class="page gt-page">${progress(g)}</div>`,
      newest = rec.log.at(-1)?.body ?? historySamples[g.id][5],
      log = `<div class="page chat gt-log">${initial(g)}<div class="gt-new" aria-live="polite">${rec.log.map((m) => bubble(g, m.body, m.time)).join('')}</div></div>`,
      fold = `<button type="button" class="gt-fold" data-goal-talk="${id}" aria-expanded="${open}" aria-label="${open ? '대화 접기' : '대화 펼치기'}"><strong>대화</strong><span>${open ? '' : esc(newest)}</span>${icon('down')}</button>`,
      body = open
        ? `<div class="gt-pair"><aside aria-label="목표">${page}</aside><div class="gt-talk">${fold}<main>${log}</main>`
        : `<main>${page}</main>`
    return `<section class="workspace gt-view">${head(g)}${coreNotice}${body}<div class="dock">${open ? '' : fold}<form class="composer glass" id="goal-send"><div class="chips">${replyChip('goal:' + id)}</div><div class="gt-target"><span>보낼 곳</span><b>${g.title}</b></div><div class="field"><textarea name="goalText" rows="1" aria-label="${destination}" placeholder="${destination}" required>${esc(rec.draft)}</textarea><button class="primary send" aria-label="${g.title}에 보내기">${icon('send')}</button></div></form></div>${open ? '</div></div>' : ''}</section>`
  }
  function setOpen(id, open) {
    const state = capture()
    // The page and the conversation scroll on their own.
    delete state.scroll.main
    records[id].open = open
    saveMessages()
    draw(current, state)
  }
  document.addEventListener('click', (e) => {
    const id = e.target.closest?.('[data-goal-talk]')?.dataset.goalTalk
    if (id === undefined || !host.contains(e.target)) return
    setOpen(+id, !records[id].open)
    host.querySelector('.gt-fold').focus({ preventScroll: true })
  })
  document.addEventListener('input', (e) => {
    if (e.target.name === 'goalText' && current.page === 'goal') {
      records[current.id].draft = e.target.value
      saveMessages()
    }
  })
  document.addEventListener(
    'toggle',
    (e) => {
      if (e.target.matches?.('.gt-progress') && host.contains(e.target) && current.page === 'goal') {
        records[current.id].progress = e.target.open
        saveMessages()
      }
    },
    true,
  )
  function append(g, body) {
    const time = new Date().toLocaleTimeString('ko-KR', {
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    })
    const answer = /승인|발행해|전송|결제|보내줘|보내 줘|취소/.test(body)
      ? '메시지는 이 목표에 남겼어요. 요청한 동작은 실행되지 않았어요.'
      : /파일|결과물|문서/.test(body)
        ? `이 목표에 연결된 결과물은 ${g.files.map((i) => files[i].name).join(', ')}입니다.`
        : g.id === 1 && /시간|숲|배편|첫차/.test(body)
          ? '첫차는 7시 10분에 도착하고 첫 배는 7시 30분에 떠나요. 항구에서 해송 숲까지는 걸어서 45분이에요.'
          : /어디|진행|남았|언제|상태|어때|얼마/.test(body)
            ? historySamples[g.id][5]
            : `「${g.title}」에 남겨 뒀어요. ${g.steps[g.done]} 단계에서 함께 볼게요.`
    const additions = [{ body }, { body: answer, time }]
    records[g.id].log.push(...additions)
    readingPlace.drop('goal:' + g.id)
    saveMessages()
    return additions
  }
  function post(value) {
    if (current.page !== 'goal' || !value?.trim()) return
    const g = goals[current.id]
    records[g.id].draft = ''
    if (replyTargets.delete('goal:' + g.id)) host.querySelector('#goal-send .chips').innerHTML = ''
    const additions = append(g, value.trim())
    if (!records[g.id].open) {
      setOpen(g.id, true)
      host.querySelector('[name="goalText"]').focus({ preventScroll: true })
      return
    }
    host
      .querySelector('.gt-new')
      .insertAdjacentHTML('beforeend', additions.map((m) => bubble(g, m.body, m.time)).join(''))
    const input = host.querySelector('[name="goalText"]')
    input.value = ''
    input.focus({ preventScroll: true })
    const main = host.querySelector('main')
    main.scrollTop = main.scrollHeight
  }

  return { conversation, post, append, hasNew, isOpen }
})()
