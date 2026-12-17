let selection = ''
const source = (a) =>
  `<small>${a.source} · ${a.author} · ${a.time} · ${a.min}분 ${a.read ? ' · ' + a.read + ' 읽음' : ''}</small>`
const reason = (a) => `<div class="reason">${by(a.a)}<small>${a.why}</small></div>`
const photo = (a) =>
  a.hero
    ? `<img width="800" height="533" class="hero" src="${demoAsset(a.hero.file)}" alt="${a.source} · 녹음 장비">`
    : ''
const controls = (a) =>
  btn('save:' + a.id, a.saved ? '저장 취소' : '저장') + btn('read:' + a.id, a.read ? '안 읽음' : '다 읽음')
function reader(a, original = false) {
  const paragraphs = a.body
    .split('\n')
    .map((p) => `<p>${a.mark ? esc(p).replace(esc(a.mark), `<mark>${esc(a.mark)}</mark>`) : esc(p)}</p>`)
    .join('')
  return `<article class="reader">${source(a)}<h2>${a.title}</h2>${original ? '' : reason(a)}
  ${original ? `<small>${a.url}</small>` : `${bar(`feed/${a.id}`)}`}
  ${photo(a)}<div class="bodycopy">${paragraphs}</div>${original ? '' : `<label>메모<textarea id="note${a.id}" data-note="${a.id}">${esc(a.note)}</textarea></label><div class="actions"><a href="#original/${a.id}" target="_blank">원문 열기 ↗</a></div><small>${a.url}</small>`}</article>`
}
function feed(id) {
  const list = articles.filter((a) => !a.hidden),
    a = list.find((x) => x.id === (id ?? 0)) || list[0]
  const headline = (x, cls) =>
    btn(
      'article:' + x.id,
      `${source(x)}<strong>${x.title}</strong><p>${x.body.split('\n')[0]}</p>${reason(x)}`,
      cls,
    )
  if (mobile.matches && id != null) return reader(a)
  return `<div class="daily"><div class="digest">${['오늘', '어제']
    .map(
      (day) =>
        `<h3>${day} · ${day === '오늘' ? '12.15' : '12.14'}</h3>` +
        list
          .filter((x) => x.day === day)
          .map((x) => headline(x, 'story ' + (!mobile.matches && a === x ? 'active' : '')))
          .join(''),
    )
    .join('')}</div>${!mobile.matches ? reader(a) : ''}</div>`
}
