import { chromium } from '@playwright/test'
import { fileURLToPath } from 'node:url'

const demo = new URL('../dist-prototype/index.html', import.meta.url)
const shots = new URL('../../docs/design/prototype/shots/', import.meta.url)
const browser = await chromium.launch()
const views = {
  pc: {
    'sidebar-desk': 'desk',
    'goal-thread': 'goal/1',
    'goal-menu': 'goal/1',
    'goal-solo': 'talk/0',
    feed: 'feed/0',
    'feed-timeline': 'feed',
    'feed-compose': 'compose',
    'feed-share': 'feed/0',
    me: 'me',
    'profile-menu': 'me',
    notices: 'me',
    settings: 'settings',
    'settings-pair': 'settings/pair-qr',
    nodes: 'nodes',
    node: 'nodes/1',
    timeline: 'world/0',
    scenarios: 'scenario',
    'scenario-detail': 'scenario/0',
    'studio-a': 'scenario/studio',
    'talk-ref': 'feed/0',
    report: 'report/0',
    'report-long': 'report/1',
    picture: 'picture/0/0',
    'picture-lost': 'picture/0/2',
    'agent-state': 'talk/0/state',
    'tool-queue': 'view/0',
    'tool-mix': 'view/1',
  },
  phone: {
    'menu-desk': 'menu',
    goals: 'home',
    'goal-thread': 'goal/1',
    'agent-state': 'talk/0/state',
    desk: 'desk',
    'feed-article': 'feed/0',
    'feed-list': 'feed',
    'share-page': 'feed/0/share',
    me: 'me',
    settings: 'settings',
    'settings-pair': 'settings/pair-qr',
    nodes: 'nodes',
    timeline: 'world/0',
    report: 'report/0',
    'report-long': 'report/1',
    picture: 'picture/0/0',
    'picture-lost': 'picture/0/2',
    'tool-queue': 'view/0',
    'tool-mix': 'view/1',
  },
}
try {
  for (const [device, routes] of Object.entries(views)) {
    const phone = device === 'phone'
    for (const [name, route] of Object.entries(routes)) {
      const page = await browser.newPage({
        locale: 'ko-KR',
        viewport: phone ? { width: 390, height: 844 } : { width: 1280, height: 800 },
        isMobile: phone,
        hasTouch: phone,
      })
      page.setDefaultTimeout(5000)
      await page.goto(demo.href + '#' + route)
      await page.locator('#app main').waitFor()
      if (name === 'goal-menu') await page.locator('[data-g=width]').click()
      if (name === 'profile-menu') await page.locator('#app [data-do=profile]').click()
      if (name === 'notices') await page.locator('#app [data-do=notices]').click()
      if (name === 'goal-solo') {
        await page.locator('[data-goal="0"]').hover()
        await page.locator('[data-g="link:0"]').click()
      }
      if (['feed-share', 'talk-ref'].includes(name))
        await page.locator('[data-do="share:feed/0"]').click()
      if (name === 'talk-ref') await page.locator('#share [data-do="sendCard:0"]').click()
      if (name === 'studio-a') {
        await page.locator('#idea input').fill('매주 금요일 정산 요약')
        await page.locator('#idea input').press('Enter')
        await page.locator('#revise input').fill('합계만 보여 줘')
        await page.locator('#revise input').press('Enter')
      }
      await page.mouse.move(0, 0)
      await page.evaluate(async () => {
        await document.fonts.ready
        await Promise.all([...document.images].map((i) => i.decode()))
      })
      const photo = name === 'feed'
      await page.screenshot({
        ...(photo ? { type: 'jpeg', quality: 94 } : {}),
        path: fileURLToPath(new URL(`${device}-${name}.${photo ? 'jpg' : 'png'}`, shots)),
        animations: 'disabled',
      })
      await page.close()
    }
  }
} finally {
  await browser.close()
}
