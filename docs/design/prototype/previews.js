const demoAsset = (name) => globalThis.demoAssets?.get(name) ?? name
const paths = {
  search: 'M16 16l5 5 M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0',
  todo: 'M5 3h14q2 0 2 2v14q0 2-2 2H5q-2 0-2-2V5q0-2 2-2Z M16 9l-5.5 5.5L8 12',
  desk: 'M2 8V6q0-2 2-2h6l3 3h7q2 0 2 2v9q0 2-2 2H4q-2 0-2-2V8h20',
  scenario: 'M4 3h6v7H3V3h1 M4 14h6v7H3v-7h1 M15 14h6v7h-7v-7h1 M17.5 2v9M13 6.5h9',
  feed: 'M12 5v16M20.001 19A2 2 0 0 0 22 17V5a2 2 0 0 0-1.999-2L16 3.002A5 5 0 0 0 12 5a5 5 0 0 0-4-2H4a2 2 0 0 0-2 2v12a2 2 0 0 0 1.999 2H8a5 5 0 0 1 4 2 5 5 0 0 1 4-2z',
  world: 'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M2 12h20M12 2q-9 10 0 20 9-10 0-20',
  chat: 'M4 20l1-5a9 8 0 1 1 4 4z',
  nodes: 'M2 4h20v12H2zM12 16v4m-5 0h10',
  settings: 'M9.671 4.136a2.34 2.34 0 0 1 4.659 0 2.34 2.34 0 0 0 3.319 1.915 2.34 2.34 0 0 1 2.33 4.033 2.34 2.34 0 0 0 0 3.831 2.34 2.34 0 0 1-2.33 4.033 2.34 2.34 0 0 0-3.319 1.915 2.34 2.34 0 0 1-4.659 0 2.34 2.34 0 0 0-3.32-1.915 2.34 2.34 0 0 1-2.33-4.033 2.34 2.34 0 0 0 0-3.831A2.34 2.34 0 0 1 6.35 6.051a2.34 2.34 0 0 0 3.319-1.915M9 12a3 3 0 1 0 6 0 3 3 0 1 0-6 0',
  account: 'M16 7a4 4 0 1 1-8 0 4 4 0 1 1 8 0M4 21a8 7 0 0 1 16 0',
  link: 'M13.41 16.95 11.65 18.72a4.5 4.5 0 0 1-6.37-6.37l1.77-1.76M10.59 7.05l1.76-1.77a4.5 4.5 0 0 1 6.37 6.37l-1.77 1.76M9.53 14.47l4.94-4.94',
  bell: 'M4 17h16l-2-4V9a6 6 0 0 0-12 0v4zM10 20q2 2 4 0M12 2v1',
  download: 'M12 15V3M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5',
  plus: 'M5 12h14M12 5v14',
  send: 'M12 20V4m-7 7 7-7 7 7',
  back: 'M14 5l-7 7 7 7',
  next: 'M9 5l7 7-7 7',
  down: 'M5 9l7 7 7-7',
  close: 'M6 6l12 12M6 18 18 6',
  menu: 'M3 6h18M3 12h18M3 18h18',
  goal: 'M21 12a9 9 0 1 1-9-9M16 12a4 4 0 1 1-4-4M12 12l9-9m-4 0v4h4',
  check: 'M4 12l5 5L20 6',
  lock: 'M5 10h14v11H5zM8 10V7a4 4 0 0 1 8 0v3M12 14v3',
  pr: 'M6 7v10M8 5a2 2 0 1 1-4 0 2 2 0 1 1 4 0M8 19a2 2 0 1 1-4 0 2 2 0 1 1 4 0M20 19a2 2 0 1 1-4 0 2 2 0 1 1 4 0M18 17V9q0-4-4-4h-2l3-3m-3 3 3 3',
  activity: 'M2 12h5l3-8 4 16 3-8h5',
  file: 'M6.5 3.5H14l4 4v13H6.5zM14 3.5v4h4',
  retry: 'M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8M21 3v5h-5M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16M8 16H3v5',
  lost: 'M6.5 6.5l11 11M17.5 6.5l-11 11',
  warn: 'M12 4 21 19.5H3zM12 10v4.5M12 17v.01',
  reconnecting: 'M21 12a9 9 0 1 1-6.2-8.56',
  offline: 'M12 20h.01M8.5 16.4a5 5 0 0 1 7 0M5 12.9a10 10 0 0 1 5.2-2.7M19 12.9a10 10 0 0 0-2-1.5M2 8.8a15 15 0 0 1 4.2-2.6M22 8.8a15 15 0 0 0-11.3-3.8M2 2l20 20',
  panel: 'M4 4h16v16H4zM14 4v16',
  list: 'M3 7l2 2 4-4M3 17l2 2 4-4M13 5h8M13 12h8M13 19h8',
  people: 'M2 20v-2a6 6 0 0 1 12 0v2M11.5 7a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0M15 4a3 3 0 0 1 0 6M16 13a6 6 0 0 1 6 6v1',
  sound: 'M4 7V4a2 2 0 0 1 2-2h9l5 5v13a2 2 0 0 1-2 2M14 2v6h6M2 19v-3a6 6 0 0 1 12 0v3M2 18h4v4H2zM10 18h4v4h-4z',
  wave: 'M2 10v3M6 6v11M10 3v18M14 8v7M18 5v13M22 10v3',
  play: 'M6 4l14 8-14 8z',
  pause: 'M5 3h5v18H5zM14 3h5v18h-5z',
  rewind: 'M3 3v5h5M3 8a10 10 0 1 1-1 4',
  clip: 'M7 13l8-8a4 4 0 1 1 6 6L11 21A6 6 0 0 1 3 13L14 2M8 12l-1 1a2 2 0 1 0 3 3l7-7',
}
function icon(key) {
  return `<svg class="icon" aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linejoin="round" stroke-linecap="round"><path d="${paths[key]}"/></svg>`
}
const palettes = [
  ['#e0e5ff', '#5045a8'],
  ['#c2eee4', '#135952'],
  ['#ffdfd5', '#963f3c'],
  ['#feecad', '#835624'],
  ['#cef1fc', '#215579'],
  ['#f5dcfa', '#764287'],
]
function portrait(i) {
  const [bg, ink] = palettes[i % 6]
  return `<svg class="face" aria-hidden="true" viewBox="0 0 48 48"><rect width="48" height="48" fill="${bg}"/><circle cx="24" cy="50" r="16" fill="${ink}"/><g transform="rotate(${i % 2 ? 7 : -6} 24 22)"><path fill="${ink}" d="${['M7 32Q3 5 23 5Q42 3 41 34Z', 'M8 24Q2 14 10 12Q10 2 22 6Q31 0 36 10Q45 12 39 26Z', 'M9 34Q0 9 23 6Q43 7 40 34Z', 'M7 22Q6 4 24 6L38 3L39 24Z', 'M6 28Q4 6 23 5T42 28Z', 'M8 25L7 6L18 10Q24 6 30 10L41 5L40 28Z'][i % 6]}"/><rect x="11" y="13" width="26" height="25" rx="12" fill="#fff4e7"/><path fill="${ink}" d="${i % 2 ? 'M10 20Q24 21 29 12L38 20Q34 2 15 11Z' : 'M10 22Q20 21 23 14L24 19Q31 17 31 14L38 23Q38 7 21 9Q9 10 10 22'}"/><path d="M19 24v2m11-2v2m-8 5q3 2 5-1" fill="none" stroke="#2a2739" stroke-width="2" stroke-linecap="round"/>${i % 3 === 1 ? `<g stroke="${ink}" fill="none"><circle cx="19" cy="25" r="5"/><circle cx="30" cy="25" r="5"/></g>` : ''}</g></svg>`
}
const esc = (s) =>
  String(s ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
// The brand's small drawing (lina-symbol-small.svg and its dark version), for heights under 36px.
const brandSymbol = () =>
  `<svg class="g-symbol" aria-hidden="true" viewBox="40.65 27.57 450.01 450.01"><path style="fill:light-dark(#3a62f0,#5c86ff)" d="M222.146 209.515A377 377 0 0 1 357.83 78.71A13 13 0 0 1 376.72 86.45A233 233 0 0 1 337.06 293.08A144 144 0 0 1 449.71 337.42A13 13 0 0 1 450.26 354.76A144 144 0 0 1 372.883 402.257A26 26 0 0 0 358.07 371.09A220 220 0 0 1 255.46 281.88A364 364 0 0 1 222.146 209.515Z"/><path style="fill:light-dark(#1f212b,#ffffff)" d="M190.98 74.68A377.00 377.00 0 0 0 244.31 288.58A233.00 233.00 0 0 0 352.99 383.05A13 13 0 0 1 355.05 405.89A233.00 233.00 0 0 1 213.71 443.76A144.00 144.00 0 0 1 78.79 284.95A233.00 233.00 0 0 1 110.59 189.64A610.00 610.00 0 0 0 165.67 69.88A13 13 0 0 1 190.98 74.68Z"/></svg>`
// The name beside the symbol, on a page that stands outside the frame.
const brandName = () => `<div class="brand-name">${brandSymbol()}LINA</div>`
const btn = (key, label, cls = '', title = '') =>
  `<button type="button" data-do="${key}" class="${cls}" ${title ? `aria-label="${title}" title="${title}"` : ''}>${label}</button>`
const by = (a) => `<span class="who" style="--ink:var(--agent-${a})">${portrait(a)}${names[a]}</span>`
const select = (key, values, value, label) =>
  `<select aria-label="${label}" data-change="${key}">${[...new Set([value, ...values])].map((v) => `<option>${esc(v)}</option>`).join('')}</select>`
const latest = (f) => f.versions.at(-1)
const rows = (v) => v.split('\n').map((r) => r.split(','))
const amount = (v) =>
  rows(v)
    .slice(1)
    .reduce((n, r) => n + Number(r[2]), 0)
const won = (n) => n.toLocaleString('ko-KR') + '원'
function preview(f, v = latest(f), against = '') {
  const diff = (line, i) => (against && against.split('\n')[i] !== line ? 'changed' : '')
  switch (f.preview) {
    case 'text':
      return `<div class="manuscript">${v
        .split('\n')
        .map((line, i) => `<div class="${diff(line, i)}">${esc(line)}</div>`)
        .join('')}</div>`
    case 'grid':
      return `<table>${rows(v)
        .map(
          (r, i) => `<tr class="${diff(r.join(','), i)}">${r.map((c) => `<td>${esc(c)}</td>`).join('')}</tr>`,
        )
        .join('')}</table>`
    case 'page':
      return `<img class="paper" alt="${v} · 첫 페이지" src="${demoAsset(`snow${f.versions.indexOf(v)}.png`)}">`
    case 'images':
      return `<div class="covers2">${['WINTER', 'DECEMBER'].map((name, i) => `<svg viewBox="0 0 165 240" role="img" aria-label="표지 ${i + 1}"><rect width="165" height="240" fill="${i ? '#183855' : '#becedc'}"/><g fill="${i ? '#eff6fd' : '#17304a'}"><path d="M0 95Q35 70 85 114T165 114V135Q123 160 80 126T0 120Z"/><text x="12" y="${v === '상단 정렬' ? 44 : 198}" font-size="25" font-weight="700">겨울 바다</text><text x="14" y="${v === '상단 정렬' ? 65 : 220}" font-size="10" letter-spacing="2">${name} / 26</text></g></svg>`).join('')}</div>`
    case 'app':
      return `<div class="calc"><small>제작비 데이터.csv · ${v}</small><strong>${won(amount(latest(files[1])) * (v === '소계' ? 1 : 1.1))}</strong></div>`
  }
}
