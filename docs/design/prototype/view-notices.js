// The notice list opened from the profile menu: over it on a desktop, a page on a phone. `unread` rows are the ones not read when the list opened.
// The agent's name leads a line drawn from an action and its object; a finished sentence keeps the name in its context.
const noticeList = [
  { a: 0, what: '겨울 바다 원고에 첫차 시간을 넣었어요.', context: '겨울 바다 특집', time: '16:20', unread: true, route: 'talk/0' },
  { a: 1, what: '비밀 정보 추가', object: '표지 시안 공유 키', context: '모바일 표지', time: '14:05', unread: true, route: 'talk/1' },
  { a: 3, what: '조판실에서 탐색 도구가 실패하기 시작했어요.', context: '기기 · 조판실', time: '어제 21:46' },
]
let noticeTab = 'all',
  noticesOpened = false
labels.notices = '알림'
function noticeRow({ a, what, object, context, time, unread, route }) {
  const body = `${portrait(a)}<span class="notice-lines"><span>${object ? `<strong>${esc(names[a])}</strong> ` : ''}${esc(what)}</span>${object ? `<small>${esc(object)}</small>` : ''}<small class="notice-meta">${[object ? '' : names[a], context, time].filter(Boolean).map(esc).join(' · ')}</small></span>${unread ? '<i class="notice-dot" role="img" aria-label="안 읽음"></i>' : ''}`
  return `<li class="${unread ? 'is-unread' : ''}">${route ? btn('go:' + route, body) : `<div>${body}</div>`}</li>`
}
function noticesView() {
  const unread = noticeList.filter((n) => n.unread)
  const tab = (key, label, count) =>
    `<button type="button" data-notices="${key}" aria-pressed="${noticeTab === key}">${label}<b>${count}</b></button>`
  const shown = noticeTab === 'all' ? noticeList : unread
  return `<section class="notices" aria-label="알림"><h2>알림</h2><div class="notice-tabs" role="group" aria-label="알림">${tab('all', '전체', noticeList.length)}${tab('unread', '안 읽음', unread.length)}</div>${shown.length ? `<ul>${shown.map(noticeRow).join('')}</ul>` : '<p>없음</p>'}</section>`
}
function openNotices() {
  // Opening the list marks its notices read, so the next opening shows them read.
  if (noticesOpened) for (const n of noticeList) n.unread = false
  noticesOpened = true
  noticeTab = 'all'
  if (mobile.matches) return go('notices')
  const at = document.querySelector('[data-do="profile"]').getBoundingClientRect()
  profileMenu.close()
  const list = document.createElement('dialog')
  list.id = 'notice-list'
  list.setAttribute('aria-label', '알림')
  list.innerHTML = noticesView()
  list.style.left = at.left + 'px'
  list.style.bottom = innerHeight - at.top + 8 + 'px'
  list.onclick = (e) => (e.target === list || e.target.closest('[data-do]')) && list.close()
  // Escape is the list's own: the page's handlers would cancel it or go back behind the list.
  const watch = new AbortController(),
    { signal } = watch
  window.addEventListener('keydown', (e) => e.key === 'Escape' && e.stopPropagation(), { capture: true, signal })
  window.addEventListener('popstate', () => list.close(), { signal })
  mobile.addEventListener('change', () => list.close(), { signal })
  list.onclose = () => {
    watch.abort()
    list.remove()
  }
  document.body.append(list)
  list.showModal()
}
document.addEventListener('click', (e) => {
  const tab = e.target.closest?.('[data-notices]')?.dataset.notices
  if (!tab) return
  if (tab === 'open') return openNotices()
  noticeTab = tab
  e.target.closest('.notices').outerHTML = noticesView()
  document.querySelector(`[data-notices="${tab}"]`).focus({ preventScroll: true })
})
// The canon checker loads this file, so a count that differs from the rows it stands for fails the check.
for (const tab of ['unread', 'all']) {
  noticeTab = tab
  const html = noticesView()
  const count = Number(html.match(/aria-pressed="true">[^<]*<b>(\d+)/)[1])
  if (html.split('<li').length - 1 !== count) throw new Error('Notice count differs from its rows: ' + tab)
}
