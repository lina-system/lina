// Me, the profile menu under its header and the notices that take the menu's place. A phone opens the last two as pages.
Object.assign(paths, {
  sun: 'M16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0M12 3v1.5M12 19.5V21M3 12h1.5M19.5 12H21M5.6 5.6l1.1 1.1M17.3 17.3l1.1 1.1M5.6 18.4l1.1-1.1M17.3 6.7l1.1-1.1',
  moon: 'M20 14.5A8.5 8.5 0 1 1 9.5 4a7 7 0 0 0 10.5 10.5z',
  eye: 'M2 12q4-7 10-7t10 7q-4 7-10 7T2 12zM15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
  checks: 'M3 7l2 2 4-4M3 17l2 2 4-4M13 6h8M13 12h8M13 18h8',
  gear: 'M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915M15 12a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
  server: 'M5 4h14q1.5 0 1.5 1.5v4Q20.5 11 19 11H5q-1.5 0-1.5-1.5v-4Q3.5 4 5 4zM5 13h14q1.5 0 1.5 1.5v4Q20.5 20 19 20H5q-1.5 0-1.5-1.5v-4Q3.5 13 5 13zM7 7.5h.5M7 16.5h.5',
})
const profileName = '김서연'
const schemes = [
  ['light', '밝게', 'sun'],
  ['dark', '어둡게', 'moon'],
  ['system', '시스템', 'nodes'],
]
let scheme = 'light',
  // null is a setting that could not be read. ?notify=unknown and ?notify=refused show the two failures.
  notifyAll = options.get('notify') === 'unknown' ? null : true,
  notifyWhy = { unknown: '읽기 실패', refused: '이 설정은 등록된 기기에서만 바꿀 수 있어서 저장하지 않음. 기기 목록에서 이 기기를 확인해야 함' }[options.get('notify')] ?? '',
  noticesOpen = false
const unreadNotices = () => noticeList.filter((n) => n.unread).length
const staysInProfile = ['notifyAll', 'notifyRetry', 'theme']
const meActions = {
  notifyAll: () => {
    notifyAll = !notifyAll
    notifyWhy = ''
  },
  notifyRetry: () => {
    notifyAll = true
    notifyWhy = ''
  },
  theme: (next) => {
    scheme = next
    setTheme(next === 'dark' || (next === 'system' && matchMedia('(prefers-color-scheme: dark)').matches))
  },
}

const profileLabel = profileName + ' 프로필'
// The portrait in the menu opens Me.
function profileButton(label, cls = '') {
  return btn('go:me', portrait(5) + label, cls, profileLabel)
}
const meRow = (key, glyph, title, line = '') =>
  `<button type="button" data-do="${key}" class="me-row"><span class="me-icon">${icon(glyph)}</span><span class="me-lines">${title}${line ? `<small>${line}</small>` : ''}</span>${icon('next')}</button>`
// The one notification setting for every device, on Me and in the profile menu.
const notifySwitch = (place, body, cls = '') => {
  const why = 'notifyWhy-' + place
  return `<button type="button" ${notifyAll === null ? 'disabled' : `role="switch" aria-checked="${notifyAll}"`} data-do="notifyAll" class="${cls}"${notifyWhy ? ` aria-describedby="${why}"` : ''}>${body('모든 기기 알림', notifyAll === null ? '' : `<small>${notifyAll ? '켜짐' : '꺼짐'}</small>`)}<i class="switch ${notifyAll === null ? 'unknown' : notifyAll ? 'on' : ''}"></i></button>
    ${notifyWhy ? `<div class="pm-why"><small id="${why}">${notifyWhy}</small>${notifyAll === null ? btn('notifyRetry', '다시 시도') : ''}</div>` : ''}`
}
const meGroup = (title, rows) => `<section><h3>${title}</h3><div class="me-card">${rows.join('')}</div></section>`
const mini = (kind) =>
  `<span class="scheme-mini" data-kind="${kind}"><span class="mini-rail"><i></i><i></i><i></i></span><span class="mini-page"><i></i><span><i></i><i></i><b></b></span></span></span>`
function appearance() {
  const option = ([kind, name, glyph]) =>
    `<button type="button" data-do="theme:${kind}" aria-pressed="${scheme === kind}"><span class="scheme-view">${(kind === 'system' ? ['light', 'dark'] : [kind]).map(mini).join('')}</span><span class="scheme-name">${icon(glyph)}${name}</span></button>`
  return `<section class="me-card appearance"><h3>화면 모드</h3><div role="group" aria-label="화면 모드">${schemes.map(option).join('')}</div></section>`
}
function meView() {
  const shown = machines.slice(0, 3).map((m) => m.name).join(', ')
  return `<div class="page me">
    <div class="me-column">
      <button type="button" class="me-card me-head" data-do="profile" aria-haspopup="dialog" aria-label="${profileLabel}"><span class="me-face">${portrait(5)}</span><span class="me-lines"><strong>${profileName}</strong>에이전트 ${agents.length}명</span><span class="me-open">${icon('down')}</span></button>
      ${meGroup('빠른 설정', [
        meRow('notices', 'bell', '알림', `읽지 않음 ${unreadNotices()}`),
        notifySwitch('me', (title, state) => `<span class="me-icon">${icon('bell')}</span><span class="me-lines">${title}${state}</span>`, 'me-row'),
      ])}
    </div>
    <div class="me-column">
      ${appearance()}
      ${meGroup('더 보기', [
        meRow('go:settings', 'gear', '설정', '알림, 에이전트, 사용량, 기기'),
        meRow('go:nodes', 'server', '노드', shown + (machines.length > 3 ? ` 외 ${machines.length - 3}개` : '')),
        meRow('go:scenario', 'checks', '시나리오'),
      ])}
    </div>
  </div>`
}
function profileRows(page = false) {
  const unread = unreadNotices()
  return `${btn('notices', icon('bell') + `<span>알림${unread ? ` · 읽지 않음 ${unread}` : ''}</span>` + icon('next'))}
    ${notifySwitch('menu', (title, state) => `${icon('bell')}<span>${title}</span>${state}`)}
    <div class="pm-mode">${icon('eye')}<span>화면 모드</span><div role="group" aria-label="화면 모드">${schemes.map(([k, name]) => `<button type="button" data-do="theme:${k}" aria-pressed="${scheme === k}">${name}</button>`).join('')}</div></div>
    <hr>
    ${btn('go:settings', icon('gear') + '<span>설정</span>' + icon('next'))}
    ${page ? '' : btn('dismiss', '<span>프로필 닫기</span><small>Esc</small>')}`
}
// The notice list (view-notices.js) under the menu's way back.
const profileBox = () =>
  noticesOpen ? `<div class="me-notices">${btn('profile', icon('back'), 'square', '뒤로')}${noticesView()}</div>` : profileRows()
