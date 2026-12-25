import './check-realistic-data.mjs'
import { readFileSync, readdirSync } from 'node:fs'
import { createContext, runInContext } from 'node:vm'
import assert from 'node:assert/strict'
const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8')
const css = readFileSync(new URL('tokens.css', import.meta.url))
const appCss = readFileSync(new URL('../../../apps/web/src/design/tokens.css', import.meta.url))
assert(css.equals(appCss), 'Prototype tokens differ from the app')
assert.match(read('index.html'), /<link [^>]*rel="stylesheet" href="tokens\.css"/)
const shared = new Set([...css.toString().matchAll(/--([\w-]+):/g)].map((m) => m[1]))
const styles = [...read('index.html').matchAll(/href="([\w.-]+\.css)"/g)].map((m) => m[1]).filter((name) => name !== 'tokens.css').map(read).join('')
assert.doesNotMatch(styles, /url\s*\(/i, 'Use approved item images instead of CSS backgrounds')
for (const [, name] of styles.matchAll(/--([\w-]+)\s*:/g))
  assert(!shared.has(name), 'Prototype overrides shared token --' + name)

function load(phone, search = '') {
  const context = createContext({
    URLSearchParams,
    location: { search },
    matchMedia: () => ({ matches: phone }),
    document: {
      addEventListener() {},
      querySelector() {
        return { addEventListener() {} }
      },
      documentElement: { classList: { contains: () => false } },
    },
    window: { addEventListener() {} },
  })
  const run = (code) => runInContext(code, context)
  for (const [, name] of read('index.html').matchAll(/<script src="([^"]+)"/g))
    run(read(name).replace(/\n(?:route|boot)\(\)\s*$/, ''))
  return run
}
const stats = (html) => {
  const buttons = [...html.matchAll(/<button\b[^>]*>[\s\S]*?<\/button>/g)].map((m) => m[0])
  const rows = [
    ...html.matchAll(/<(div|nav) class="(?:social|actions|shareActions)\b([^"]*)"[^>]*>([\s\S]*?)<\/\1>/g),
  ].filter((m) => !m[2].includes('versions'))
  return {
    count: buttons.filter((s) => s.includes('대화로')).length,
    max: Math.max(0, ...rows.map((m) => (m[3].match(/<(button|a)\b/g) || []).length)),
  }
}
let checked = 0
for (const phone of [false, true]) {
  const run = load(phone)
  let total = 0
  let maxActions = 0
  const approved = new Set(
    run(
      `[brandSymbol(),...Object.keys(paths).map(icon),...names.map((_,i)=>portrait(i)),...files[4].versions.flatMap(v=>preview(files[4],v).match(/<svg[\\s\\S]*?<\\/svg>/g)),menu().match(/<svg[\\s\\S]*?<\\/svg>/)[0],...recipes.map(r=>illustration(r.art)),...files.map(f=>deskArt(f.preview)),pairMark]`,
    ),
  )
  const paths = run(
    `['menu','todo','search','compose','settings',...Object.keys({...settingPages,...pairPages}).map(k=>'settings/'+k),...Object.keys(enterPages).map(k=>'pair/'+k),'nodes',...Object.keys(nodePages).map(k=>'nodes/'+k),'me','profile','notices',...tools.map((_,i)=>'view/'+i),'scenario/studio',...names.flatMap((_,i)=>['talk/'+i,'talk/'+i+'/attach','talk/'+i+'/assign',...besideChat.map(s=>'talk/'+i+'/'+s)]),...runs.map(r=>'talk/'+r.a+'/'+r.id),...monitors.map(m=>'talk/'+m.a+'/monitor'),...articles.map(a=>'original/'+a.id),...reports.map(r=>'report/'+r.id),...pictureRuns.flatMap(r=>r.files.map((_,i)=>'picture/'+r.id+'/'+i)),...Object.entries(collections).flatMap(([kind,items])=>[kind,...items.flatMap(x=>[kind+'/'+x.id,kind+'/'+x.id+'/comments'])])]`,
  )
  function check(path, html) {
    checked++
    const s = stats(html),
      detail = /^scenario\/\d+$/.test(path)
    maxActions = Math.max(maxActions, s.max)
    // The phone's top-left slot holds one button: the menu on home, Back below it. Never both on one screen.
    if (phone) assert(!(html.includes('data-do="go:menu"') && html.includes('data-do="back"')), path + ' shows menu and Back')
    assert.equal(s.count, detail ? 1 : 0, path + ' conversation buttons')
    if (detail) assert(html.includes('대화로 시작'))
    assert(s.max <= 4, path + ' actions ' + s.max)
    assert(!/에게 보내기|인용해 대화|undefined|NaN/.test(html), path)
    for (const [svg] of html.matchAll(/<svg[\s\S]*?<\/svg>/g))
      assert(approved.has(svg), path + ' unapproved graphic')
    for (const [, src] of html.matchAll(/<img[^>]+src="(.*?)"/g))
      assert(['studio.jpg', 'snow0.png', 'snow1.png'].includes(src), path + ' photo')
    if (path !== 'scenario') assert(!/class="art"/.test(html), path)
    if (path.startsWith('world')) assert(!/<img/.test(html), path)
    if (path.startsWith('desk') || path.startsWith('talk')) assert(!/studio\.jpg/.test(html), path)
    if (path.startsWith('feed') || path.startsWith('original')) {
      // The shared article's card in the timeline has the photo, and so does the article itself.
      const card = run('feedView') === 'timeline' && (path === 'feed' || (!phone && /^feed\/\d+$/.test(path)))
      const own = ['original/0', 'feed/0', 'feed/0/share'].includes(path)
      assert.equal((html.match(/<img\b/g) || []).length, Number(card) + Number(own), path)
    }
    if (path.startsWith('feed') || path.startsWith('original'))
      assert(
        [...html.matchAll(/<img[^>]+src="(.*?)"/g)].every((m) => m[1] === 'studio.jpg'),
        path,
      )
    for (const [, action] of html.matchAll(/data-do="([^":]+)/g))
      assert(
        run(`Object.hasOwn(actions,'${action}')`) ||
          ['share', 'dismiss', 'mention', 'note', 'notices', 'profile', 'replyTo'].includes(action),
        action,
      )
    return s
  }
  // The notification switch and the scheme are set on Me and in its profile menu, never in the menu itself.
  const onlyInProfile = (html, where) => {
    assert.equal((html.match(/data-do="go:me"/g) || []).length, 1, where + ' profile button')
    assert(!/data-do="(?:notifyAll|theme)/.test(html), where + ' sets notifications or the scheme outside Me')
  }
  for (const m4 of [false, true]) {
    const path = phone ? 'menu' : 'desk'
    const html = run(`m4=${m4};current=parse('${path}');screen(current)`)
    check(path, html)
    const links = [...html.matchAll(/data-do="(go|talk):([^"]+)"/g)].map(([, kind, value]) =>
      kind === 'talk' ? 'talk' : value,
    )
    const top = m4
      ? ['search', 'todo', 'desk', 'feed']
      : ['search', 'todo', 'scenario', 'feed', 'world', 'desk']
    if (phone || m4) {
      // The phone menu is a page of destinations under home; agents live in the home list. M4 keeps its old menu.
      const listsAgents = m4
      assert.deepEqual(links, [...top, ...(listsAgents ? Array(6).fill('talk') : []), 'settings', 'nodes', 'me'])
      onlyInProfile(html, path)
      if (listsAgents) assert.match(html, /<nav>[^]*?data-do="go:desk"[^]*?<\/nav><h4>대화<\/h4>/)
      else assert.doesNotMatch(html, /<h4>대화|data-do="go:goals"/)
    } else {
      const rail = run('goalSidebar.mini()')
      const tree = run('goalSidebar.tree()')
      check('rail', rail)
      check('goals', tree)
      assert.deepEqual(
        [...rail.matchAll(/data-do="go:([^"]+)"/g)].map((m) => m[1]),
        // The brand symbol goes home too, above the five destinations.
        ['home', 'home', 'feed', 'desk', 'search', 'settings', 'me'],
      )
      onlyInProfile(rail, 'rail')
      assert.equal((tree.match(/data-g="link:\d+"[^>]+aria-label="[^"]+ · 관련 작업 보기"/g) || []).length, 8)
      assert.deepEqual(
        [...tree.matchAll(/data-do="talk:(\d+)"/g)].map((m) => Number(m[1])),
        [0, 1, 2, 3, 4, 5],
      )
      assert.equal((tree.match(/data-g="show:/g) || []).length, 8)
      // The rail has no faces. The face filter sits above the goal list, and the list has no pin or close.
      assert.doesNotMatch(rail, /data-(?:do="talk|g="(?:owner|reset))/)
      assert.equal((rail.match(/class="face"/g) || []).length, 1, 'rail faces')
      assert.doesNotMatch(tree, /data-g="(?:pin|close|open)"/)
      // The list folds from its own head. To-dos open from the row above the agents.
      assert.doesNotMatch(rail, /data-g="width"/)
      assert.match(tree, /<h2>홈<\/h2><button type="button" data-g="width"[^>]+aria-expanded="true"/)
      assert.equal((tree.match(/data-do="go:todo"/g) || []).length, 1)
    }
    if (phone && !m4) {
      const goalsPage = run(`current=parse('home');screen(current)`)
      assert.equal(run(`parse('goals').route`), 'home')
      // Home is the first page: no way back, the menu button on top, each agent's state and last line.
      assert.doesNotMatch(goalsPage, /data-do="back"/)
      assert.match(goalsPage, /<header><button type="button" data-do="go:menu"[^>]*>[^]*?<\/button><h1/)
      assert.equal((goalsPage.match(/class="g-last"/g) || []).length, 6)
      assert.equal(run(`parse('').route`), 'home')
      assert.deepEqual(
        [...goalsPage.matchAll(/data-do="talk:(\d+)"/g)].map((m) => Number(m[1])),
        [0, 1, 2, 3, 4, 5],
      )
      // The phone list starts with the same face row as the desktop list.
      const row = (html) => html.match(/<div class="goal-people">[^]*?<\/div>/)[0]
      assert.equal(row(goalsPage), row(run('mobile.matches=false;goalSidebar.tree()')))
      run('mobile.matches=true')
      assert.match(row(goalsPage), /data-g="reset"[^>]+aria-pressed="true"/)
      assert.equal((row(goalsPage).match(/data-g="owner:\d"/g) || []).length, 6)
    }
    assert(!html.includes('data-do="layout:'))
  }
  run('m4=false')
  const profile = run('profileRows()')
  check('profile', profile)
  assert.match(profile, /data-do="notices"[^]*role="switch" aria-checked="true" data-do="notifyAll"[^]*data-do="theme:light" aria-pressed="true"[^]*data-do="theme:dark" aria-pressed="false"[^]*data-do="theme:system" aria-pressed="false"[^]*data-do="go:settings"/)
  // Me draws the switch as its second quick setting, with the value of the menu.
  assert.match(run('meView()'), /빠른 설정[^]*data-do="notices"[^]*role="switch" aria-checked="true" data-do="notifyAll"[^]*켜짐[^]*화면 모드/)
  for (const view of ['profileRows()', 'meView()']) {
    assert.match(run(`notifyAll=false;${view}`), /aria-checked="false" data-do="notifyAll"[^]*꺼짐/)
    // A setting that could not be read is neither on nor off, and its row offers to read it again.
    const unread = run(`notifyAll=null;notifyWhy='읽기 실패';${view}`)
    assert.doesNotMatch(unread, /role="switch"|aria-checked|켜짐|꺼짐/)
    assert.match(unread, /disabled data-do="notifyAll"[^]*class="switch unknown"[^]*읽기 실패[^]*data-do="notifyRetry"/)
    run(`notifyAll=true;notifyWhy=''`)
  }
  const unreadPush = run(`pushOn=null;settingPages.alerts[1]()+settingPages.alerts[2]()`)
  assert.match(unreadPush, /알림 설정을 읽지 못함[^]*disabled[^]*class="switch unknown"/)
  assert.doesNotMatch(unreadPush, /role="switch"|aria-checked|켜짐|꺼짐/)
  run('pushOn=true')
  // The spending limits are three labelled fields with one save action, and the search finds them.
  const spending = run('settingPages.advanced[2]()').match(/<h3>지출 상한<\/h3>[^]*?<\/section>/)?.[0] ?? ''
  assert.deepEqual([...spending.matchAll(/<label>(.*?)<input[^>]* value="(.*?)"/g)].map(([, label, value]) => [label, value]), [
    ['하루 지출 상한', '120'],
    ['월 지출 상한', '600'],
    ['지출 초과 허용 (%)', '50'],
  ])
  assert.equal(spending.match(/<button/g)?.length, 1)
  assert.match(run(`settingQuery='예산';settingResults()`), /지출 상한/)
  run(`settingQuery=''`)
  if (phone) {
    for (const path of ['home', 'related/1', 'profile']) check(path, run(`current=parse('${path}');screen(current)`))
    // Every row of the connection page opens the goal or file it names.
    const linked = run(`current=parse('related/1');screen(current)`)
    const rows = [...linked.matchAll(/<button[^>]*data-do="go:(?:goal|desk)\/\d+"[^>]*class="g-(?:connection|step)/g)]
    assert(rows.length > 1 && rows.length === (linked.match(/class="g-(?:connection|step)/g) || []).length, 'a connection row opens nothing')
    // Share and the profile menu are pages on a phone. Nothing is drawn from the bottom.
    const sharePage = run(`current=parse('feed/0/share');screen(current)`)
    check('feed/0/share', sharePage)
    assert.match(sharePage, /<h1[^>]*>공유<\/h1>[^]*data-do="sendCard:0"/)
    assert.doesNotMatch(sharePage + run(`sheet('feed/0')`), /class="(?:handle|cancel)"/)
    assert.doesNotMatch(run('views.profile()'), /data-do="dismiss"/)
  }
  // Back climbs the hierarchy. Siblings share a level and replace each other.
  const up = (path) => JSON.parse(run(`JSON.stringify(ancestors(parse('${path}')))`))
  // On a phone home is the root: conversations and goals sit under it, the menu's destinations under the menu.
  assert.deepEqual(up('talk/2'), phone ? ['home'] : [])
  assert.deepEqual(up('goal/1'), phone ? ['home'] : [])
  // A monitor's card names it with the core's line and opens it above its conversation, which has no composer there.
  assert.deepEqual(up('talk/4/monitor'), [...(phone ? ['home'] : []), 'talk/4'])
  assert.match(run(`current=parse('talk/4');screen(current)`), /data-do="go:talk\/4\/monitor"[^]*?설문 응답 수[^]*?응답 86건 \(80건 이상\)[^]*?<\/button>/)
  assert.match(run(`current=parse('talk/4/monitor');screen(current)`), /data-do="back"[^]*반복 작업<\/h1>[^]*<h2>설문 응답 수<\/h2>[^]*실행 기록/)
  assert.doesNotMatch(run(`current=parse('talk/4/monitor');screen(current)`), /id="send"/)
  assert.equal(run(`parse('talk/0/monitor').route`), 'talk/0')
  assert.deepEqual(up('menu'), phone ? ['home'] : [])
  assert.deepEqual(up('feed/0/share'), [...(phone ? ['home', 'menu'] : []), 'feed', 'feed/0'])
  assert.deepEqual(up('compose'), [...(phone ? ['home', 'menu'] : []), 'feed'])
  const same = (a, b) => run(`parentOf(parse('${a}'))===parentOf(parse('${b}'))`)
  assert(same('talk/0', 'talk/3') && same('talk/0', 'goal/1') && same('desk/0', 'desk/2') && same('todo', 'feed'))
  assert(!same('desk', 'desk/0') && !same('feed/0', 'feed/0/comments'))
  if (phone) assert(!same('talk/0', 'todo'))
  // A desktop opens on a conversation, not on Desk.
  if (!phone) assert.equal(run(`parse('').route`), 'talk/0')
  // Feed opens on the timeline with the shared articles in it. An article opens beside the chosen list on a desktop.
  const feedPage = (path, view) => run(`feedView='${view}';current=parse('${path}');screen(current)`)
  const opened = phone ? 0 : 1
  assert.match(feedPage('feed', 'timeline'), /data-feed="write"[^]*data-feed="timeline" aria-pressed="true">타임라인<[^]*data-feed="articles" aria-pressed="false">아티클</)
  for (const [view, row] of [['timeline', 'shared'], ['articles', 'story']]) {
    const rows = (html, state) => (html.match(new RegExp(`class="${row} ${state}"`, 'g')) || []).length
    const list = feedPage('feed', view), article = feedPage('feed/1', view)
    assert.deepEqual([rows(list, ''), rows(list, 'active')], [6, 0], view)
    assert.deepEqual([rows(article, ''), rows(article, 'active')], [5 * opened, opened], view + ' beside an article')
    assert.equal((list.match(/class="reader"/g) || []).length, 0)
  }
  // The sweep above draws the timeline. The article list is held to the same rules.
  for (const path of ['feed', ...run('articles.map(a=>`feed/${a.id}`)')]) check(path, feedPage(path, 'articles'))
  run("feedView='timeline'")
  assert.match(run("current=parse('compose');screen(current)"), /<h1[^>]*>글쓰기<\/h1>[^]*form="post" disabled>게시</)
  // A tool sits under Desk. Its parts come from its definition: the counts match the list and an empty list offers the form.
  assert.deepEqual(up('view/0').at(-1), 'desk')
  const tool = (id) => run(`current=parse('view/${id}');screen(current)`)
  assert.match(tool(0), /전체<span class="view-count">0<[^]*검토할 항목이 없어요<\/p><button type="button" data-do="toolFocus"/)
  assert.match(run(`addToTool({title:'계약서'});screen(current)`), /전체<span class="view-count">1<[^]*검토할 항목<span>1<[^]*<td>계약서<\/td>/)
  run('tools[0].sources.items.length=0')
  assert.equal((tool(1).match(/role="tab"/g) || []).length, 3)
  assert.match(run(`toolActions.toolSort('at');screen(current)`), /aria-sort="ascending"[^]*0:48[^]*1:12[^]*2:05/)
  // Reply is a small word directly after the time.
  assert.match(run(`current=parse('talk/0');screen(current)`), /<small>16:20<\/small><button type="button" data-do="replyTo" class="reply-mark" >답장<\/button>/)
  assert.match(run(`current=parse('goal/1');screen(current)`), /<\/small><button type="button" data-do="replyTo" class="reply-mark" >답장<\/button>/)
  // The right panel holds one agent's state: beside the chat on a desktop, a page of its own on a phone.
  const state = (a, sub = 'state') => run(`current=parse('talk/${a}/${sub}');screen(current)`)
  const sections = (html) =>
    Object.fromEntries([...html.matchAll(/<section class="state-group"><h3>(.*?)<\/h3>([^]*?)<\/section>/g)].map((m) => [m[1], m[2]]))
  const full = state(0),
    shown = sections(full)
  assert.deepEqual(Object.keys(shown), ['오늘 World에서', '요즘 우리', '취향', '목표', '기록과 설정'])
  assert.match(full, /class="person-card">[^]*진행 중 · /)
  assert.equal(full.includes('id="send"'), !phone, 'the chat stays beside the panel on a desktop only')
  assert.equal((full.match(/data-do="back"/g) || []).length, 1, 'the panel has one way out')
  // The chat beside the panel is still the agent's conversation: its replies and reading place use that key.
  for (const sub of ['state', 'routines']) assert.equal(run(`conversationKey(parse('talk/0/${sub}'))`), phone ? null : 'agent:0')
  assert.deepEqual(up('talk/0/state'), [...(phone ? ['home'] : []), 'talk/0'])
  for (const a of run('names.map((_,i)=>i)'))
    for (const title of ['오늘 World에서', '요즘 우리', '취향'])
      assert(!/\d|%|<(?:meter|progress)/.test((sections(state(a))[title] ?? '').replace(/<svg[^]*?<\/svg>|data-do="[^"]*"/g, '')), title + ' holds a number')
  // Nothing is drawn for what an agent has no data for.
  assert.deepEqual(Object.keys(sections(state(3))), ['목표', '기록과 설정'])
  assert.match(state(3), /쉬는 중/)
  // The routines are a page above the state. A pause there is the state its row on the first page shows.
  assert.deepEqual(up('talk/0/routines'), [...(phone ? ['home'] : []), 'talk/0', 'talk/0/state'])
  assert.deepEqual(up('talk/0/note1'), [...(phone ? ['home'] : []), 'talk/0', 'talk/0/state', 'talk/0/notebook'])
  assert.match(state(0, 'routines'), /정기 실행[^]*만든 이 김서연[^]*모니터[^]*만든 이 리나/)
  assert.match(shown['기록과 설정'], /사용 중 2/)
  run('actions.pauseRoutine(0)')
  assert.match(state(0, 'routines'), /aria-checked="false"[^]*aria-checked="true"/)
  assert.match(state(0), /사용 중 1/)
  run('actions.pauseRoutine(0)')
  for (const id of run('goals.map(g=>g.id)')) {
    const html = run(`current=parse('goal/${id}');screen(current)`)
    check('goal/' + id, html)
    assert(html.includes(run(`goals[${id}].title`) + '에 메시지'))
    assert(html.includes('id="goal-send"'))
  }
  for (const path of paths) {
    const html = run(`current=parse('${path}');more='';screen(current)`)
    const s = check(path, html)
    total += s.count
    if (/^(desk|scenario|feed|world)\/\d+$/.test(path)) {
      assert(html.includes(`data-item="${path}"`), path)
      check(path, run(`more='${path}';screen(current)`))
      const menu = run(`sheet('${path}')`)
      check('share', menu)
      assert(menu.includes(run(`esc(item('${path}').title)`)) && menu.includes(run(`item('${path}').source`)))
    }
  }
  assert(total <= 5, 'Too many conversation buttons: ' + total)
  // A report states only what its data holds: no state badge, and a reading time counted from its own text.
  for (const { id, a } of JSON.parse(run('JSON.stringify(reports)'))) {
    const html = run(`screen(parse('report/${id}'))`)
    assert.doesNotMatch(html, /게시됨|검토 중/, 'report/' + id + ' badge')
    assert(html.includes(run(`'읽는 시간 '+Math.max(1,Math.ceil(chars(reports[${id}].versions.at(-1).body)/500))+'분'`)))
    assert.equal((html.match(/<table>/g) || []).length, (html.match(/class="reportTable" tabindex="0"/g) || []).length)
    assert.deepEqual(up('report/' + id), phone ? ['home', 'talk/' + a] : ['talk/' + a])
    assert(run(`current=parse('talk/${a}');screen(current)`).includes(`data-do="go:report/${id}"`), 'report/' + id + ' card')
  }
  // A run's pictures: the counter, steps that stop at the ends, one thumbnail each, and a lost file without a picture.
  for (const { id, a, files: pictures } of JSON.parse(run('JSON.stringify(pictureRuns)'))) {
    assert(run(`current=parse('talk/${a}');screen(current)`).includes(`data-do="go:picture/${id}/0"`), 'picture/' + id + ' card')
    for (const [at, file] of pictures.entries()) {
      const html = run(`screen(parse('picture/${id}/${at}'))`), stage = html.match(/<div class="picturePaper">[^]*?<div class="pictureStrip">/)[0]
      assert(html.includes(`<b>${at + 1} / ${pictures.length}</b>`))
      assert.deepEqual([...html.matchAll(/data-step="(\w+)"[^>]*?( disabled)?>/g)].map((m) => Boolean(m[2])), [at === 0, at === pictures.length - 1])
      assert.equal((html.match(/<div class="pictureStrip">([^]*?)<\/div>/)[1].match(/<button/g) || []).length, pictures.length)
      assert.equal(/<img/.test(stage), Boolean(file.src), file.name)
      assert.equal(/ download="/.test(html), Boolean(file.src), file.name)
      if (!file.src) assert.match(stage, /그림을 찾을 수 없음[^]*다시 시도[^]*이전 그림 보기/)
    }
  }
  for (const [search, banner] of [
    ['', null],
    ['?disconnected', '실시간 연결을 다시 잇는 중'],
    ['?disconnected=offline', '연결 끊김'],
  ]) {
    const html = load(phone, search)(`screen(parse('todo'))`)
    check('todo', html)
    const shown = html.match(/class="connection-banner[^"]*">[^]*?<b>(.*?)<\/b><small>마지막 갱신 \d\d:\d\d<\/small>[^]*?<form/)
    assert.equal(shown?.[1] ?? null, banner, 'todo' + search + ' banner')
  }
  for (const i of [0, 1, 2])
    check(
      'scenario/studio',
      run(`newDraft('매주 금요일 정산 요약');studioMode=${i};draft.result=sample(draft);studio()`),
    )
  for (const f of run('files.map(f=>f.id)')) check('desk/' + f, run(`compare=0;screen(parse('desk/${f}'))`))
  check('scenario/0', run(`picker=true;screen(parse('scenario/0'))`))
  check('todo', run(`expanded=1;screen(parse('todo'))`))
  const { left, top } = run(
    'popoverPosition({left:1220,right:1264,top:760,bottom:804},{width:446,height:260},1280,844)',
  )
  assert(left >= 12 && left + 446 <= 1268 && top + 260 <= 752)
  const start = run('popoverPosition({left:0,right:44,top:10,bottom:54},{width:446,height:260},1280,844)')
  assert(start.left === 12 && start.top === 62)
  assert.equal(run('draft.result.includes("500,000원")'), true)
  assert(
    run(
      `reply('world/0','@모아 어때?');thread('world/0').replies.at(-1).a===2&&comments('world/0').includes('골목')`,
    ),
  )
  assert(
    run(
      'shouldReturn(156,390,0)&&!shouldReturn(155,390,0)&&shouldReturn(30,390,.46)&&!shouldReturn(30,390,.45)',
    ),
  )
  const log = run(`revise('합계만 보여 줘');studioMode=0;studio()`)
  assert.match(log, /정산 요약 만들기[\s\S]+합계만 보여 줘[\s\S]+<mark class="revision">합계만 표시<\/mark>/)
  assert.equal((log.match(/<li>/g) || []).length, 4)
  assert.equal((log.match(/실행 조건 · 매주 금요일/g) || []).length, 2)
  assert(
    run(
      `revise('매주 월요일로 바꿔 줘');draft.time==='매주 월요일' && draft.steps.length===2 && sample(draft)==='합계 500,000원'`,
    ),
  )
  assert(run(`articles.filter(x=>x.hero).length===1&&events.every(x=>!x.photo)`))
  console.log(
    `${phone ? 'Phone' : 'Desktop'}: ${total} conversation buttons, up to ${maxActions} actions per row`,
  )
}
// The two dashes are a rule for words. A capture's compressed bytes read as one by chance, so captures are read for
// everything else, and only names and text files for the dashes.
const dash = /[\u2013\u2014]/
const capture = /\.(?:png|jpe?g|pdf)$/
const blocked =
  /\/(?:Users|home)\/|[A-Z]:\\Users\\|Mac[B]ook|[a-z0-9-]+\.(?:local|lan|internal|ts\.net)\b|(?:clau[d]e|gp[t]-|gemi[n]i|son[n]et|op[u]s|gro[k]-)|[\w.]+@[\w.]+\.[a-z]+|010[- ]?\d{4}[- ]?\d{4}|\d{4}-\d{2}-\d{2}_[\w-]{16,}|\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b/i
// A PNG's pixel data is compressed bytes too, and reads as a short pattern such as an address by chance. A PNG is read
// without its IDAT chunks: its name and its other chunks, where a tool writes text, are still read.
function readable(path) {
  const bytes = readFileSync(path)
  if (!path.endsWith('.png')) return bytes.toString('utf8')
  const kept = []
  for (let at = 8; at + 12 <= bytes.length; ) {
    const end = at + 12 + bytes.readUInt32BE(at)
    if (bytes.toString('latin1', at + 4, at + 8) !== 'IDAT') kept.push(bytes.subarray(at, end))
    at = end
  }
  return Buffer.concat(kept).toString('utf8')
}
for (const file of readdirSync(new URL('.', import.meta.url), { recursive: true, withFileTypes: true })) {
  if (!file.isFile()) continue
  const path = file.parentPath + '/' + file.name
  const text = readable(path)
  const dashed = dash.test(file.name) || (!capture.test(file.name) && dash.test(text))
  assert(!blocked.test(file.name) && !blocked.test(text) && !dashed, 'Private or prohibited text in ' + file.name)
}
console.log(checked + ' renders checked. Shared tokens match. No prohibited text found.')
