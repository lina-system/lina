const machines = [
  { name: '편집실', running: 1, cap: 2, on: true, line: '연결됨', keeper: 0, tools: [['탐색', '정상 · 로그인됨', '로그인']] },
  {
    name: '조판실',
    running: 1,
    cap: 1,
    on: true,
    line: '연결됨 · 탐색 로그인 필요',
    alert: true,
    keeper: 1,
    tools: [['탐색', '로그인 필요 · 2시간 전', '로그인']],
  },
  { name: '녹음실', running: 0, cap: 1, on: false, line: '연결 끊김', alert: true, keeper: 3, tools: [] },
]
const modelNames = ['모델 가', '모델 나', '모델 다']
const depths = ['낮음', '보통', '높음']
const accessWords = ['읽기만', '작업 폴더 쓰기', '전체']
const settingChanges = [
  ['리나 기본 모델 모델 나', '12월 17일 09:12 · 앱'],
  ['방해 금지 22:15~07:10', '12월 16일 21:40 · 앱'],
  ['편집실 동시 작업 2', '12월 15일 18:05 · CLI'],
]
let undoing = false

const setLines = (title, sub) =>
  `<span class="set-lines"><span>${title}</span>${sub ? `<small>${sub}</small>` : ''}</span>`
const setRow = (title, sub = '', end = '') => `<div class="set-row">${setLines(title, sub)}${end}</div>`
const setLink = (route, title, sub = '', face = '') =>
  btn('go:' + route, face + setLines(title, sub) + icon('next'), 'set-row')
const setGroup = (title, rows) =>
  `<section class="set-group">${title ? `<h3>${title}</h3>` : ''}<div>${rows.join('')}</div></section>`
const setValue = (text) => `<small class="set-end">${text}</small>`
const setPick = (label, options, chosen) =>
  `<label>${label}<select aria-label="${label}">${options.map((o) => `<option ${o === chosen ? 'selected' : ''}>${o}</option>`).join('')}</select></label>`
const setPage = (parent, word, title, body) =>
  `<div class="page settings${parent === 'nodes' ? ' is-node' : ''}">${btn('go:' + parent, icon('back') + word, 'set-crumb')}<h2 class="set-title">${title}</h2>${body}</div>`

const settingPages = {
  alerts: [
    '알림',
    () => `방해 금지 ${quietHours.join('~')}`,
    () =>
      `<section class="set-group"><h3>방해 금지</h3><div class="set-form hours"><label>시작<input type="time" value="${quietHours[0]}"></label><label>종료<input type="time" value="${quietHours[1]}"></label>${btn('saveHours', '저장', 'set-save')}</div></section>`,
  ],
  agents: [
    '에이전트',
    () => names.slice(0, 3).join(', ') + ` 외 ${names.length - 3}개`,
    () =>
      setGroup(
        '',
        names.map((name, i) => setLink('talk/' + i, name, modelNames[i % 3] + ' · ' + depths[i % 3], portrait(i))),
      ),
  ],
  models: [
    '모델',
    () => modelNames[0] + ' · 대체 모델 ' + modelNames[1],
    () =>
      `<section class="set-group"><h3>용도별 모델</h3><div class="set-form lines">${['목표', '하위 에이전트 S', '하위 에이전트 M', '하위 에이전트 L'].map((use, i) => setPick(use, modelNames, modelNames[i % 3]) + setPick('생각 깊이', depths, depths[2 - (i % 3)])).join('')}<button type="button" class="set-save" disabled>저장</button></div></section>` +
      setGroup('임베딩', [setRow('색인', '', setValue('임베딩 가'))]),
  ],
  usage: [
    '사용량',
    () => '오늘 180 · 이번 달 3,250',
    () =>
      setGroup('토큰 사용량', [
        setRow('합계', '오늘 180 · 이번 주 910 · 이번 달 3,250'),
        setRow(names[0], '오늘 120 · 이번 주 640 · 이번 달 2,100'),
        setRow(names[4], '오늘 60 · 이번 주 270 · 이번 달 1,150'),
      ]),
  ],
  connections: ['연결', () => '일정, 메일', () => setGroup('연결', ['일정', '메일'].map((x) => setRow(x, '', setValue('연결됨'))))],
  devices: [
    '기기',
    () => machines.map((m) => m.name).join(', '),
    () =>
      setGroup(
        '일하는 컴퓨터',
        machines.map((m, i) => setLink('nodes/' + i, m.name, m.line)),
      ),
  ],
  history: [
    '기록',
    () => settingChanges[0][0],
    () =>
      setGroup('', [
        undoing
          ? `<div class="set-row set-ask" role="alertdialog" aria-label="이전 설정으로 되돌리기"><span class="set-lines">이전 설정으로 되돌리기</span>${btn('undo:', '되돌리기', 'set-danger')}${btn('undo:', '취소')}</div>`
          : btn('undo:ask', setLines('한 단계 되돌리기'), 'set-row set-danger'),
      ]) +
      setGroup(
        '바꾼 기록',
        settingChanges.map(([what, when]) => setRow(what, when)),
      ),
  ],
  advanced: [
    '고급',
    () => '배정 규칙, 접근 권한, 버전',
    () =>
      setGroup('배정 규칙', [
        setRow('1. 문서 → 모델 나', '', btn('rule:', '삭제')),
        setRow('2. 급함 · S → 모델 다', '', btn('rule:', '위로') + btn('rule:', '삭제')),
        setRow('그 외 → 모델 가'),
      ]) +
      `<section class="set-group"><h3>접근 권한</h3><div class="set-form">${modelNames.map((m, i) => setPick(m, accessWords, accessWords[i])).join('')}</div></section>`,
  ],
}
const settingGroups = [
  ['사용 환경', ['alerts', 'agents']],
  ['모델과 데이터', ['models', 'usage', 'connections']],
  ['기기와 관리', ['devices', 'history', 'advanced']],
]
function settingsView(id) {
  if (id) return setPage('settings', '설정', settingPages[id][0], settingPages[id][2]())
  return `<div class="page settings is-index">${settingGroups.map(([title, ids]) => setGroup(title, ids.map((key) => setLink('settings/' + key, settingPages[key][0], settingPages[key][1]())))).join('')}</div>`
}

function nodesView(id) {
  if (id) return nodePage(machines[id])
  const rows = machines.map((m, i) =>
    btn(
      'go:nodes/' + i,
      `<b>${m.name}</b><span>${m.running} / ${m.cap}</span><span>${m.on ? '켜짐' : '꺼짐'}</span><small class="${m.alert ? 'is-alert' : ''}">${m.line}</small>`,
      'node-row',
    ),
  )
  return `<div class="page settings is-index"><div class="node-bar">${btn('add', '노드 추가')}</div><div class="node-table"><div class="node-row node-head" aria-hidden="true"><span>기기</span><span>작업 / 한도</span><span>배정</span><span>상태</span></div>${rows.join('')}</div></div>`
}
function nodePage(m) {
  const flag = (title, on) => setRow(title, '', btn('flag:', on ? '켜짐' : '꺼짐'))
  return setPage(
    'nodes',
    '노드',
    m.name,
    setGroup('작업 배정', [
      flag('새 작업 받기', m.on),
      setRow(`동시 작업 <strong>${m.cap}</strong>`, '', btn('flag:', '−', '', '동시 작업 줄이기') + btn('flag:', '+', '', '동시 작업 늘리기')),
      flag('저장소 작업', true),
      flag('빠른 머신', m.cap > 1),
    ]) +
      (m.tools.length ? setGroup('도구', m.tools.map(([name, line, act]) => setRow(name, line, btn('flag:', act)))) : '') +
      setGroup('노드', [
        setRow('노드 이름', m.name, btn('flag:', '편집')),
        setRow('맡은 에이전트', names[m.keeper], btn('flag:', '편집')),
        setRow('토큰', '', btn('flag:', '교체', '', '토큰 교체')),
        setRow('노드', '', btn('flag:', '제거', 'set-danger', '노드 제거')),
      ]),
  )
}
