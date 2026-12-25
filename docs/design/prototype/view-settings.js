const machines = [
  {
    name: '편집실',
    running: 1,
    cap: 2,
    on: true,
    line: '연결됨',
    keeper: 0,
    tools: [['탐색', '정상 · 로그인됨', '로그인']],
    seen: '방금',
    room: '메모리 6 GB · 프로세서 2.5개 · GPU 0개',
    facts: ['리눅스', 'x86_64', '컨테이너 슬롯', '없음'],
    grants: [null, null, null],
    space: '120 GB',
  },
  {
    name: '조판실',
    running: 1,
    cap: 1,
    on: true,
    line: '연결됨 · 탐색 로그인 필요',
    alert: true,
    keeper: 1,
    tools: [['탐색', '로그인 필요 · 2시간 전', '로그인']],
    seen: '방금',
    facts: ['macOS', 'aarch64', '기기 전체', 'macOS 작업만'],
    grants: [true, false, null],
  },
  {
    name: '녹음실',
    running: 0,
    cap: 1,
    on: false,
    line: '연결 끊김',
    alert: true,
    keeper: 3,
    tools: [],
    seen: '3시간 전',
    room: '메모리 4 GB · 프로세서 2개 · GPU 0개',
    facts: ['리눅스', 'x86_64', '컨테이너 슬롯', '없음'],
    grants: [null, null, null],
    space: '40 GB',
  },
]
const toolNames = ['도구 가', '도구 나', '도구 다']
const depths = ['낮음', '보통', '높음']
const accessWords = ['읽기만', '작업 폴더 쓰기', '전체']
const settingChanges = [
  ['조판실 동시 작업 1', '12월 17일 09:12 · 앱'],
  ['녹음실 끔', '12월 16일 21:40 · 앱'],
  ['편집실 동시 작업 2', '12월 15일 18:05 · CLI'],
]
let undoing = false,
  pushOn = true
let settingQuery = ''
Object.assign(paths, {
  agents: 'M12 4v4M5 8h14v11H5zM2 13v3M22 13v3M9 12.5v2M15 12.5v2',
  accounts: 'M6 6h12v12H6zM10 10h4v4h-4zM9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4',
  usage: 'M4 4v16h16M9 16v-5M13 16V8M17 16v-3',
  connections: 'M9 2v6M15 2v6M6 8h12v3a6 6 0 0 1-12 0zM12 17v5',
  devices: 'M5 5h14v10H5zM2 19h20',
  servers: 'M3 4h18v7H3zM3 13h18v7H3zM7 7.5h.01M7 16.5h.01',
  history: 'M3 12a9 9 0 1 0 3-6.7L3 8M3 3v5h5M12 7v5l3 2',
  undo: 'M9 6 4 11l5 5M4 11h10.5a4.5 4.5 0 0 1 0 9H11',
  command: 'M8.5 7.5 4 12l4.5 4.5M15.5 7.5 20 12l-4.5 4.5',
  missing: 'M6.5 3.5H14l4 4v13H6.5zM14 3.5v4h4',
})

const setLines = (title, sub) =>
  `<span class="set-lines"><span>${title}</span>${sub ? `<small>${sub}</small>` : ''}</span>`
// A line of several facts breaks between them, never inside one.
const setParts = (line) =>
  line
    .split(' · ')
    .map((part, i, all) => `<span class="set-whole">${part}${i < all.length - 1 ? ' ·' : ''}</span>`)
    .join(' ')
const setRow = (title, sub = '', end = '', lead = '') => `<div class="set-row">${lead}${setLines(title, sub)}${end}</div>`
const setLink = (route, title, sub = '', face = '') =>
  btn('go:' + route, face + setLines(title, sub) + icon('next'), 'set-row')
const setGroup = (title, rows, aside = '') =>
  `<section class="set-group">${title ? `<h3>${title}${aside ? `<span>${aside}</span>` : ''}</h3>` : ''}<div>${rows.join('')}</div></section>`
const setPill = (text) => `<small class="set-pill">${text}</small>`
const setValue = (text) => `<small class="set-end">${text}</small>`
// One line per service, and under it one per account that gives nothing. An account whose state is not known says so before its last amount, with the time of that reading, and has no bar.
const setQuota = (service, text, left, accounts = []) =>
  `<div class="set-row set-quota"><span class="set-lines"><span>${service}</span>${left == null ? '' : `<progress max="100" value="${left}" aria-label="${service} 남은 양"></progress>`}</span>${setValue(setParts(text))}${accounts.map(([number, state]) => `<small class="set-account"><span>계정 ${number}</span><span>${setParts(state)}</span></small>`).join('')}</div>`
const setLead = (key) => `<span class="set-lead">${icon(key)}</span>`
const setChoice = (title, detail, on) =>
  `<button type="button" role="radio" class="set-choice" aria-checked="${on}" data-do="flag"><i class="set-radio"></i>${setLines(title, detail)}</button>`
const setFacts = (title, facts) =>
  `<section class="set-group"><div class="set-facts"><h3>${title}</h3>${facts.map(([name, value]) => setRow(name, '', setValue(value))).join('')}</div></section>`
const setPick = (label, options, chosen) =>
  `<label>${label}<select aria-label="${label}">${options.map((o) => `<option ${o === chosen ? 'selected' : ''}>${o}</option>`).join('')}</select></label>`
const setSpending = () =>
  `<section class="set-group"><h3>지출 상한</h3><div class="set-form set-spending">${[
    ['하루 지출 상한', 120],
    ['월 지출 상한', 600],
    ['지출 초과 허용 (%)', 50],
  ]
    .map(([label, value]) => `<label>${label}<input inputmode="decimal" value="${value}"></label>`)
    .join('')}<button type="button" class="set-save" disabled>저장</button></div></section>`
const setColumns = (main, aside) => `<div class="set-columns"><div>${main}</div><div>${aside}</div></div>`
const setOffline = (m) => (m.on ? '' : setGroup('', [setRow(m.name + ' 연결 끊김', '새 작업을 받지 못함')]))
// A disconnected node keeps the values of its last report, with that report's time.
const lastValues = (m) => (m.on ? '' : '마지막 값 ' + m.seen)
const nodeStatus = (m) =>
  setGroup('', [
    setRow(
      m.name,
      `${setParts(`${m.line} · 마지막 확인 ${m.seen}`)}<br>${setParts(m.room || '남은 자원 측정 안 됨')}`,
      m.on ? setPill(m.room ? '사용 가능' : '연결됨') : '',
      setLead('servers'),
    ),
  ])
const nodeFacts = (m) =>
  setGroup(
    '측정값',
    [
      ...['운영체제', '아키텍처', '할당 방식', '작업 조건'].map((name, i) => setRow(name, '', setValue(m.facts[i]))),
      setRow('여유 공간', '', setValue(m.space || '측정 안 됨') + (m.on && m.space ? setPill('사용 가능') : '')),
    ],
    lastValues(m),
  )
// A permission nobody checked is neither allowed nor denied.
const grantWord = (granted) => (granted == null ? '확인 안 됨' : granted ? '허용됨' : '거부됨')
const nodePermissions = (m) => {
  const tools = m.tools.length ? m.tools.map(([name, line]) => name + ' ' + line.split(' · ')[0]) : ['도구 없음']
  return setGroup(
    '앱 권한',
    [
      ...['화면 기록', '화면 제어', '브라우저'].map((name, i) => setRow(name, '', setValue(grantWord(m.grants[i])))),
      setRow('도구 접근', setParts(tools.join(' · '))),
    ],
    lastValues(m),
  )
}
const setCrumbs = (above, title) =>
  mobile.matches
    ? ''
    : `<nav class="set-crumbs" aria-label="설정">${icon('settings')}${btn('go:settings', '설정')}${icon('next')}${btn('go:settings/' + above, settingTitle(above))}${icon('next')}<b>${title}</b></nav>`
const setPage = (title, body, { device, narrow, nested, end } = {}) =>
  setShell(
    `<div class="page settings${narrow ? ' is-narrow' : ''}">${nested ? setCrumbs(nested, title) : ''}${body}</div>`,
    { title, device, nested, end },
  )
const setStats = (stats) =>
  `<dl class="set-stats">${stats.map(([name, value, unit]) => `<div><dt>${name}</dt><dd><strong>${value}</strong> ${unit}</dd></div>`).join('')}</dl>`

const usageWindows = ['오늘', '이번 주', '이번 달']
const usageUses = [
  ['목표 작업', [100, 500, 1790]],
  ['일반 대화', [50, 240, 840], '미집계 1건'],
  ['하위 작업 · 검증', [30, 140, 520]],
  ['기억 임베딩', [0, 30, 100], '실패 2건'],
]
let usagePeriod = 2
const usageTotal = (period) => usageUses.reduce((sum, [, tokens]) => sum + tokens[period], 0)
const usagePeriods = () =>
  `<div class="set-periods" role="radiogroup" aria-label="기간">${usageWindows.map((name, i) => `<button type="button" role="radio" aria-checked="${i === usagePeriod}" data-do="period:${i}">${name}</button>`).join('')}</div>`
const usageRows = () =>
  usageUses
    .filter(([, tokens]) => tokens[usagePeriod])
    .map(([name, tokens, calls]) => {
      const share = Math.round((tokens[usagePeriod] / usageTotal(usagePeriod)) * 100)
      return `<div class="set-row set-use">${setLines(name, calls)}<progress max="100" value="${share}" aria-hidden="true"></progress><small>${share}%</small><b>${tokens[usagePeriod].toLocaleString('ko-KR')} 토큰</b></div>`
    })

const settingPages = {
  alerts: [
    '알림',
    () => (pushOn === null ? '알림 설정을 읽지 못함' : `알림 받기 ${pushOn ? '켜짐' : '꺼짐'}`),
    () =>
      setGroup(mobile.matches ? '' : '알림', [
        setRow(
          '알림 받기',
          pushOn === null ? '알림 설정을 읽지 못함' : '',
          `<button type="button" ${pushOn === null ? 'disabled' : `role="switch" aria-checked="${pushOn}"`} aria-label="알림 받기" data-do="devicePush"><i class="switch ${pushOn === null ? 'unknown' : pushOn ? 'on' : ''}"></i></button>`,
          mobile.matches ? '' : setLead('bell'),
        ),
      ]),
  ],
  agents: [
    '에이전트',
    () => names.slice(0, 3).join(', ') + ` 외 ${names.length - 3}개`,
    () =>
      setGroup(
        '',
        names.map((name, i) => setLink('talk/' + i, name, '생각 깊이 ' + depths[i % 3], portrait(i))),
      ),
  ],
  'default-runner': [
    '기본 실행 도구',
    () => toolNames[0],
    () =>
      setColumns(
        `<section class="set-group"><h3>기본 실행 도구</h3></section><div class="set-choices" role="radiogroup" aria-label="기본 실행 도구">${setChoice('LINA', '', false)}${setChoice(toolNames[0], '서비스 가', true)}${setChoice(toolNames[1], '서비스 나', false)}${setChoice(toolNames[2], '서비스 다', false)}</div>`,
        setFacts('지금 설정', [
          ['기본 실행 도구', toolNames[0]],
          ['범위', '새 작업 전체'],
        ]),
      ),
  ],
  accounts: [
    '구독 계정',
    () => '서비스 가, 서비스 나, 서비스 다',
    () =>
      setGroup('남은 양', [
        setQuota('서비스 가', '가장 적은 한도 · 남은 양 40% · 2일 후', 40, [
          [1, '다 씀 · 3일 후'],
          [3, '로그인 필요'],
          [4, '확인 못 함 · 측정 시각 모름 · 남은 양 72%'],
          [5, '확인 못 함'],
        ]),
        setQuota('서비스 나', '확인 못 함 · 7시간 전 측정 · 가장 적은 한도 · 남은 양 40%', null),
        setQuota('서비스 다', '쓸 수 있는 계정 없음', null, [
          [1, '일시 중지됨'],
          [2, '로그인 필요'],
        ]),
      ]),
  ],
  usage: [
    '사용량',
    () => '오늘 180 · 이번 달 3,250',
    () =>
      (mobile.matches ? usagePeriods() : '') +
      (mobile.matches
        ? setGroup('토큰 사용량', [setRow('합계', usageWindows.map((name, i) => `${name} ${usageTotal(i).toLocaleString('ko-KR')}`).join(' · '))])
        : setStats(usageWindows.map((name, i) => [name, usageTotal(i).toLocaleString('ko-KR'), '토큰']))) +
      setGroup('항목별 사용량', usageRows()) +
      setGroup('에이전트', [
        setRow(names[0], '오늘 120 · 이번 주 640 · 이번 달 2,100'),
        setRow(names[4], '오늘 60 · 이번 주 270 · 이번 달 1,150'),
      ]),
  ],
  connections: [
    '연결',
    () => '연결된 서비스 없음',
    () => {
      const login = `<section class="set-group"><div class="set-card"><h3>외부 서비스 로그인</h3>${setPick('에이전트', names, names[0])}<label>서버 이름<input placeholder="예: 사내 문서함"></label><label>계정<input placeholder="기본 계정"></label><button type="button" class="set-save" disabled>로그인</button></div></section>`
      const services =
        `<section class="set-group"><h3>연결된 서비스</h3><div class="set-empty"><span>${icon('connections')}</span><strong>연결된 서비스 없음</strong></div></section>` +
        setGroup('', [setRow('모델 게이트웨이', '', setValue('연결됨'))])
      return mobile.matches ? services + login : setColumns(login, services)
    },
  ],
  devices: [
    '기기',
    () => machines.map((m) => m.name).join(', '),
    () =>
      setGroup(
        '일하는 컴퓨터',
        machines.map((m, i) => setLink('nodes/' + i, m.name, m.line)),
      ) + machines.map(setOffline).join(''),
  ],
  history: [
    '기록',
    () => settingChanges[0][0],
    () =>
      setGroup('', [
        undoing
          ? `<div class="set-row set-ask" role="alertdialog" aria-label="이전 설정으로 되돌리기"><span class="set-lines">이전 설정으로 되돌리기</span>${btn('undo:', '되돌리기', 'set-danger')}${btn('undo:', '취소')}</div>`
          : `<div class="set-row">${setLead('undo')}${setLines('한 단계 되돌리기', '가장 최근 변경 · ' + settingChanges[0][1])}${btn('undo:ask', '되돌리기', 'set-plain')}</div>`,
      ]) +
      setGroup(
        '바꾼 기록',
        settingChanges.map(
          ([what, when]) =>
            `<div class="set-row">${setLead(when.endsWith('CLI') ? 'command' : 'devices')}${setLines(what)}${setValue(when)}</div>`,
        ),
      ),
  ],
  advanced: [
    '고급',
    () => '배정 규칙, 접근 권한, 버전',
    () =>
      setColumns(
        setGroup('배정 규칙', [
          setRow('1. 문서 → 도구 나', '', btn('rule:', '삭제')),
          setRow('2. 급함 · S → 도구 다', '', btn('rule:', '위로') + btn('rule:', '삭제')),
          setRow('그 외 → 도구 가'),
        ]) +
          setGroup('기본값', [setLink('settings/default-runner', '기본 실행 도구', toolNames[0])]),
        `<section class="set-group"><h3>접근 권한</h3><div class="set-form">${toolNames.map((m, i) => setPick(m, accessWords, accessWords[i])).join('')}</div></section>` + setSpending(),
      ),
  ],
}
const settingGroups = [
  ['사용 환경', ['alerts', 'agents']],
  ['사용량과 연결', ['accounts', 'usage', 'connections']],
  ['기기와 관리', ['devices', 'nodes', 'history', 'advanced']],
]
const settingTitles = { nodes: '노드' }
const settingIcons = { alerts: 'bell', nodes: 'servers', advanced: 'settings' }
const settingTitle = (key) => settingTitles[key] || settingPages[key][0]
const settingRoute = (key) => (key === 'nodes' ? key : 'settings/' + key)
// Title, where it stands, whom it reaches, other names for it, and its route.
const settingPlaces = () => [
  ...settingGroups.flatMap(([group, keys]) =>
    keys.map((key) => [settingTitle(key), group, '모든 에이전트', settingWords[key] || '', settingRoute(key)]),
  ),
  ['배정 규칙', '고급', '모든 에이전트', '작업 라벨', 'settings/advanced'],
  ['지출 상한', '고급', '계정 전체', '비용 예산 한도', 'settings/advanced'],
  ...names.map((name, i) => [name, '에이전트', name + '만', '에이전트 담당', 'talk/' + i]),
  ...machines.map((m, i) => [m.name, '기기', m.name + '만', '기기 노드 컴퓨터', 'nodes/' + i]),
]
const settingWords = {
  alerts: '소식 푸시',
  agents: '담당 비서',
  accounts: '구독 계정 한도 남은 양',
  usage: '토큰 비용',
  connections: '커넥터 mcp 계정 로그인',
  devices: '컴퓨터 노드',
  history: '이력 되돌리기',
  advanced: '규칙 권한 버전',
}
function settingResults() {
  const asked = settingQuery.trim().toLowerCase().split(/\s+/)
  const found = settingPlaces().filter(([title, path, , words]) =>
    asked.every((word) => `${title} ${path} ${words}`.toLowerCase().includes(word)),
  )
  return found.length
    ? found
        .map(([title, path, scope, , route]) => btn('go:' + route, setLines(title, path + ' · ' + scope), 'set-item'))
        .join('')
    : '<p class="set-none" role="status">결과 없음</p>'
}
function settingNav(device) {
  if (settingQuery.trim()) return settingResults()
  const item = (key) =>
    btn(
      'go:' + settingRoute(key),
      icon(settingIcons[key] || key) + settingTitle(key),
      'set-item' +
        ((device === -1 && key === 'devices') ||
        (device == null &&
          (current?.id === key ||
            (key === 'nodes' && page === 'nodes') ||
            (key === 'advanced' && current?.id === 'default-runner')))
          ? ' active'
          : ''),
    )
  const list = machines
    .map((m, i) =>
      btn(
        'go:nodes/' + i,
        icon('devices') + `<span class="grow">${m.name}</span><i class="set-dot ${m.alert ? (m.on ? 'is-failing' : 'is-offline') : ''}"></i>`,
        'set-item is-device' + (+device === i ? ' active' : ''),
        m.name + ' · ' + m.line,
      ),
    )
    .join('')
  return settingGroups
    .map(
      ([title, keys]) =>
        `<h3>${title}</h3>${keys.map((key) => item(key) + (key === 'devices' && device != null ? list : '')).join('')}`,
    )
    .join('')
}
const settingField = () =>
  `<input id="settingSearch" type="search" placeholder="설정 검색" aria-label="설정 검색" value="${esc(settingQuery)}">`
// A desktop keeps the menu beside every page, each with its own header. A phone shows one level at a time.
const setShell = (body, { title, device, nested, end = '', over = '' }) =>
  mobile.matches
    ? body
    : `<div class="set-side"><header><h2 class="grow">설정</h2>${btn('go:account', icon('back'), 'square', '프로필')}</header><nav class="set-menu" aria-label="설정">${settingField()}<div id="settingNav">${settingNav(device)}</div></nav></div><div class="set-body"><header>${nested || device != null ? btn('back', icon('back'), 'square', '뒤로') : ''}<h1 class="grow">${title}</h1>${end}${modeButton()}</header><main>${body}</main>${over}</div>`
function settingsView(id) {
  if (id)
    return setPage(settingPages[id][0], settingPages[id][2](), {
      narrow: ['alerts', 'agents', 'accounts'].includes(id),
      nested: id === 'default-runner' ? 'advanced' : undefined,
      end: id === 'usage' ? usagePeriods() : undefined,
    })
  const index = settingGroups
    .map(([title, keys]) =>
      setGroup(
        title,
        // The menu beside a wide index already leads to the nodes.
        keys
          .filter((key) => mobile.matches || key !== 'nodes')
          .map((key) =>
            setLink(
              settingRoute(key),
              settingTitle(key),
              key === 'nodes' ? machines.length + '대' : settingPages[key][1](),
              mobile.matches ? '' : setLead(settingIcons[key] || key),
            ),
          ),
      ),
    )
    .join('')
  return setShell(
    `<div class="page settings is-index">${mobile.matches ? settingField() : ''}<div id="settingIndex">${mobile.matches && settingQuery.trim() ? settingResults() : index}</div></div>`,
    { title: '설정' },
  )
}
document.addEventListener('input', ({ target }) => {
  if (target.id !== 'settingSearch') return
  settingQuery = target.value
  if (mobile.matches) {
    refresh()
    $('#settingSearch').focus()
  } else $('#settingNav').innerHTML = settingNav(page === 'nodes' && Object.hasOwn(machines, current.id) ? current.id : undefined)
})

const nodePages = { ...machines, join: '노드 추가', missing: '옛 편집실' }
const joinForm = () =>
  `<div class="set-dialog-head"><h2>${nodePages.join}</h2>${btn('go:nodes', icon('close'), 'square', '닫기')}</div>${joinFields()}<div class="set-dialog-actions">${btn('go:nodes', '취소', 'set-plain')}<button type="button" class="set-save" disabled>코드 받기</button></div>`
const joinFields = () => '<div class="set-form"><label>노드 이름<input placeholder="예: 등대"></label></div>'
function nodesView(id) {
  if (id === 'missing') return missingNode(nodePages.missing)
  if (id === 'join' && mobile.matches)
    return setPage(nodePages.join, joinFields() + '<button type="button" class="set-save" disabled>코드 받기</button>')
  if (id && id !== 'join') return nodePage(machines[id])
  const join = btn('go:nodes/join', nodePages.join, 'set-save')
  const list = setGroup(
    '노드 상태',
    machines.map(
      (m, i) =>
        `<div class="set-row">${btn('go:nodes/' + i, (mobile.matches ? '' : setLead('devices')) + setLines(m.name, setParts(m.on && m.room ? '사용 가능 · ' + m.room : m.line)), 'set-open')}${m.on ? (m.alert ? btn('flag:', '탐색 로그인', 'set-plain') : setPill('연결됨')) : ''}</div>`,
    ),
  )
  const stats = setStats([
    ['실행 중인 작업', machines.reduce((sum, m) => sum + m.running, 0), '개'],
    ['동시 작업 한도', machines.reduce((sum, m) => sum + m.cap, 0), '개'],
    ['연결 끊긴 노드', machines.filter((m) => !m.on).length, '대'],
  ])
  return setShell(
    `<div class="page settings">${mobile.matches ? `<div class="node-bar">${join}</div>` : ''}${mobile.matches ? list : `<div class="has-stats"><div>${list}</div>${stats}</div>`}</div>`,
    {
      title: '노드',
      end: join,
      over:
        id === 'join'
          ? `<div class="set-scrim"></div><div class="set-dialog" role="dialog" aria-modal="true" aria-label="${nodePages.join}">${joinForm()}</div>`
          : '',
    },
  )
}
const missingNode = (name) =>
  setPage(
    name,
    `<section class="set-missing"><span>${icon('missing')}</span><h3>${name} 찾을 수 없음</h3><div>${btn('flag:', '다시 시도', 'set-save')}${btn('go:settings/devices', '기기 목록')}</div></section>`,
    { device: -1 },
  )
function nodePage(m) {
  const flag = (title, on) => setRow(title, '', btn('flag:', on ? '켜짐' : '꺼짐'))
  const own = setGroup('작업 배정', [
    flag('새 작업 받기', m.on),
    setRow('작업 / 한도', '', setValue(`${m.running} / ${m.cap}`)),
    setRow(`동시 작업 <strong>${m.cap}</strong>`, '', btn('flag:', '−', '', '동시 작업 줄이기') + btn('flag:', '+', '', '동시 작업 늘리기')),
    flag('저장소 작업', true),
    flag('빠른 머신', m.cap > 1),
  ])
  const tools = m.tools.length
    ? setGroup('도구', m.tools.map(([name, line, act]) => setRow(name, line, btn('flag:', act))), lastValues(m))
    : ''
  const node = setGroup('노드', [
    setRow('노드 이름', m.name, btn('flag:', '편집')),
    setRow('맡은 에이전트', names[m.keeper], btn('flag:', '편집')),
    setRow('토큰', '', btn('flag:', '교체', '', '토큰 교체')),
    setRow('노드', '', btn('flag:', '제거', 'set-danger', '노드 제거')),
  ])
  const main = own + tools + nodePermissions(m)
  // A phone has no second column, so the state stands over the settings.
  const body = mobile.matches
    ? setOffline(m) + nodeStatus(m) + setColumns(main, node + nodeFacts(m))
    : setColumns(main, setOffline(m) + node + nodeStatus(m) + nodeFacts(m))
  return setPage(m.name, body, { device: machines.indexOf(m) })
}
