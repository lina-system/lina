function plusMinutes(time, n) {
  const [h, m] = time.split(':').map(Number)
  return [h + Math.floor((m + n) / 60), (m + n) % 60].map((x) => String(x).padStart(2, '0')).join(':')
}
function author(a, time) {
  return `<div class="inline"><strong>${a === null ? '김서연' : names[a]}</strong><small>${time || '지금'}</small></div>`
}
function replies(key, limit) {
  return thread(key)
    .replies.slice(0, limit)
    .map(
      (r) =>
        `<div class="strand response ${r.a == null ? 'mine' : ''}">${portrait(r.a ?? 5)}<div>${author(r.a, r.time)}<p>${esc(r.text).replace(/@(리나|모아|이든|하루|솔|유리)/g, '<b class="mention">@$1</b>')}</p></div></div>`,
    )
    .join('')
}
function post(e, detail = false, writing = false) {
  const key = 'world/' + e.id,
    q = e.id === 4 ? events[3] : e.id === 5 ? events[2] : null
  return `<article class="post ${detail ? 'full' : ''}" ${detail ? '' : `data-do="go:${key}"`}><div class="strand">${portrait(e.a)}<div>${author(e.a, e.time)}${detail ? `<p>${e.text}</p>` : btn('go:' + key, e.text, 'postBody')}${q ? btn('go:world/' + q.id, by(q.a) + `<small>${q.time}</small><span>${q.text}</span>`, 'quote') : ''}${writing ? '' : bar(key)}</div></div>${replies(key, detail ? undefined : 1)}${detail && !writing ? btn('comment:' + key, '답글 남기기', 'row') : ''}</article>`
}
function timeline(id) {
  return `<div class="page stream">${
    id == null
      ? [...events]
          .reverse()
          .map((e) => post(e))
          .join('')
      : post(events[id], true)
  }</div>`
}
