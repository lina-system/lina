import { expect, test, type Page } from "@playwright/test";
import { gotoSynthetic, LIST_ROUTES, serveCore, withToken } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("raised lists share a tinted pane and a centered column with room inside each card", async ({ page }) => {
  for (const route of ["settings", "settings/agents", "nodes", "scenarios", "todos"]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=prepared");
    const card = page.locator(route === "scenarios" ? ".scenario-catalog .empty" : ".group-card").last();
    await expect(card).toBeVisible();
    const layout = await card.evaluate(list => {
      // Beside the menu a list under a title of its own lies flat in the titled card, which is then the raised surface.
      const el = list.closest(".settings-body .is-titled") ?? list;
      // Beside the settings menu a short list is a centered column and any other page starts at the left, 24px in.
      const page = el.closest(".settings-body > .settings"), painted = el.closest(".phone-main, .list-pane, .detail-pane")!, pane = page?.parentElement ?? painted;
      const p = pane.getBoundingClientRect(), c = (el.closest(".settings-columns") ?? el).getBoundingClientRect();
      const short = page?.matches(".settings-index, [data-page=agents]");
      return { widest: page ? (short ? 568 : 1064) : 850, gutter: page ? 24 : 16, centered: !page || !!short, left: c.left - p.left, right: p.right - c.right, width: c.width, available: pane.clientWidth,
        inset: getComputedStyle(el).paddingLeft, ground: getComputedStyle(painted).backgroundColor };
    });
    if (layout.centered) expect.soft(Math.abs(layout.left - layout.right), route).toBeLessThanOrEqual(1);
    else expect.soft(layout.left, route).toBe(layout.gutter);
    expect.soft(layout.width, route).toBe(Math.min(route === "scenarios" ? 552 : layout.widest, layout.available) - 2 * layout.gutter);
    expect.soft(layout.inset, route).toBe(route === "scenarios" ? "32px" : layout.gutter === 24 ? "20px" : "16px");
    expect.soft(layout.ground, route).toMatch(layout.gutter === 24 ? /^rgb\((244, 244, 245|34, 34, 36)\)$/ : /^rgb\((248, 248, 248|28, 28, 30)\)$/);
  }
});

test("a scenario screen fits its pane when an item opens beside it", async ({ page }) => {
  for (const width of [900, 1024, 1440]) for (const route of ["scenarios", "scenarios/one"]) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, `#/${route}`, `&width=${width}`);
    const card = page.locator(".list-pane .scenario-empty");
    await expect(card).toBeVisible();
    await page.keyboard.press("Control+k");
    const search = page.getByTestId("search-palette");
    await search.getByRole("textbox").fill("릴리스 변경");
    await search.getByText("릴리스 변경 목록 정리", { exact: true }).first().click();
    await expect(page).toHaveURL(/#\/items\/k-101$/);
    await expect(page.locator(".detail-pane")).toBeVisible();
    const layout = await card.evaluate(el => {
      const pane = el.closest(".list-pane")!, p = pane.getBoundingClientRect(), c = el.getBoundingClientRect();
      return { overflow: pane.scrollWidth - pane.clientWidth, left: c.left - p.left, right: p.left + pane.clientLeft + pane.clientWidth - c.right };
    });
    expect.soft(layout, `${width} ${route}`).toEqual({ overflow: 0, left: 16, right: 16 });
  }
});

test("Me centres its columns on the tinted pane and every card fills its column", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  await expect.soft(page.locator(".person-more")).toBeVisible();
  const { ground, left, right, columns } = await page.locator(".me-screen").evaluate(el => {
    const pane = el.closest(".phone-main, .list-pane")!.getBoundingClientRect(), all = [...el.querySelectorAll(".me-column")];
    return { ground: getComputedStyle(el.parentElement!).backgroundColor, left: all[0].getBoundingClientRect().left - pane.left, right: pane.right - all.at(-1)!.getBoundingClientRect().right,
      columns: all.map(column => [column.getBoundingClientRect().width, ...[...column.querySelectorAll(".group-card")].map(card => card.getBoundingClientRect().width)]) };
  });
  expect(ground).toMatch(page.viewportSize()!.width > 900 ? /^rgb\((244, 244, 245|34, 34, 36)\)$/ : /^rgb\((248, 248, 248|28, 28, 30)\)$/);
  expect(Math.abs(left - right)).toBeLessThanOrEqual(1);
  for (const [column, ...cards] of columns) expect(cards).toEqual([column, column]);
});

test("profile controls have equal heights and a shared trailing inset", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  const bounds = await page.locator(".me-screen .settings-row > *").evaluateAll(nodes => nodes.map(row => ({
    height: row.getBoundingClientRect().height,
    inset: row.getBoundingClientRect().right - row.lastElementChild!.getBoundingClientRect().right,
  })));
  expect(bounds).toEqual(Array(5).fill({ height: 65, inset: 0 }));
});

test("a long reason on the notification switch wraps clear of its name and leaves the switch in its row", async ({ page }) => {
  const refusal = "알림 설정을 저장할 수 없습니다. 이 설정은 소유자의 기기에서만 바꿀 수 있습니다. 기기 목록에서 이 기기가 등록되어 있는지 확인해야 합니다.";
  await serveCore(page, { routes: [...LIST_ROUTES, ["settings"]], onApi: async (route, url) => {
    if (url.pathname !== "/api/lina/settings" || route.request().method() !== "PATCH") return false;
    await route.fulfill({ status: 422, json: { error: { code: "invalid", message: refusal } } });
    return true;
  } });
  await withToken(page, "token", "/app/#/me");
  for (const place of ["me-quick", "profile-menu"]) {
    if (place === "profile-menu") await page.getByTestId("person").click();
    const at = page.getByTestId(place), toggle = at.getByTestId("notification-switch"), height = (await toggle.boundingBox())!.height;
    await toggle.click();
    await expect(at.getByText(refusal)).toBeVisible();
    const fits = await toggle.evaluate((row, was) => {
      const [name, knob] = [row.querySelector("span:not(.switch)")!, row.querySelector(".switch")!].map(el => el.getBoundingClientRect());
      const box = row.getBoundingClientRect(), text = document.createRange(), reason = row.nextElementSibling!.querySelector("small")!;
      text.selectNodeContents(reason);
      const word = text.getBoundingClientRect(), mark = row.querySelector(".icon")!.getBoundingClientRect(), me = !!row.closest(".settings-row");
      return { clear: word.top >= box.bottom && word.top >= name.bottom, inside: knob.right <= box.right && knob.bottom <= box.bottom && word.right <= box.right, row: box.height === was,
        start: Math.abs(word.left - (me ? name.left : mark.left)) <= 1 };
    }, height);
    expect.soft(fits, place).toEqual({ clear: true, inside: true, row: true, start: true });
  }
});

test("quick add placeholder and task titles share a text start", async ({ page }) => {
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const start = await page.locator(".quick-add-form input:not([type=date])").evaluate(el =>
    el.getBoundingClientRect().left + parseFloat(getComputedStyle(el).paddingLeft) + parseFloat(getComputedStyle(el).borderLeftWidth));
  const offsets = await page.locator(".todo-section .todo-line .title").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().left));
  expect(offsets.length).toBeGreaterThan(1);
  for (const x of offsets) expect.soft(Math.abs(x - start)).toBeLessThanOrEqual(1);
});

test("node states end on one line and the add action has its own surface", async ({ page }) => {
  await gotoSynthetic(page, "#/nodes");
  const ends = await page.getByTestId("node-row").locator(".settings-pill, button").evaluateAll(nodes => nodes.map(n => n.getBoundingClientRect().right));
  expect(ends).toHaveLength(2);
  expect(ends).toEqual(Array(2).fill(ends[0]));
  await expect(page.getByTestId("node-join")).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
});

test("the rows by use share their columns and stay inside the card", async ({ page }) => {
  await gotoSynthetic(page, "#/settings/usage", "&usage=demo");
  const read = () => page.getByTestId("usage-use").evaluateAll(all => all.map(el => {
    const row = el.getBoundingClientRect(), box = (selector: string) => el.querySelector(selector)!.getBoundingClientRect();
    return { name: box(".usage-name").left, bar: [box("progress").left, box("progress").width], share: box(".usage-share").right, tokens: box(".usage-tokens").right, inside: box(".usage-tokens").right <= row.right };
  }));
  const rows = await read();
  expect(rows).toHaveLength(7);
  expect(rows).toEqual(Array(7).fill({ ...rows[0], inside: true }));
  // The largest number a sum can hold widens the column of every row alike.
  await page.getByTestId("usage-use").nth(1).locator(".usage-tokens").evaluate(el => { el.textContent = `${Number.MAX_SAFE_INTEGER.toLocaleString("ko-KR")} 토큰`; });
  const wide = await read();
  expect(wide).toEqual(Array(7).fill({ ...wide[0], inside: true }));
  expect(wide[0].bar[1]).toBeGreaterThan(80);
});

test("a service's line is never cut on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/settings/accounts", "&settings=accounts");
  await expect(page.getByTestId("quota-account")).toHaveCount(5);
  const lines = await page.getByTestId("service-quota").locator(".settings-value").evaluateAll(all => all.map(el => ({ cut: el.scrollWidth > el.clientWidth, inside: el.getBoundingClientRect().right <= el.closest("li")!.getBoundingClientRect().right })));
  expect(lines).toEqual(Array(11).fill({ cut: false, inside: true }));
});

test("quick add, grouping and cards line up, with space for a wrapped goal", async ({ page }) => {
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const bar = (await page.locator(".quick-add-form").boundingBox())!;
  for (const selector of [".todo-head", ".todo-section h3", ".todo-section .rows"]) {
    const box = (await page.locator(selector).first().boundingBox())!;
    expect.soft([box.x, box.width]).toEqual([bar.x, bar.width]);
  }
  await expect(page.locator(".todo-line .lines").first()).toHaveCSS("row-gap", "8px");
});

test("Desk only accents filters with applied values", async ({ page }) => {
  await gotoSynthetic(page, "#/desk");
  const toggle = page.locator(".desk-filter-toggle");
  const phone = page.viewportSize()!.width < 900;
  // A phone's filter matches the search button beside it; a window's is a raised pill of its own.
  const rest = phone ? page.locator(".desk-search-form [type=submit]") : toggle;
  const neutral = await rest.evaluate(el => getComputedStyle(el).backgroundColor);
  const ink = await rest.evaluate(el => getComputedStyle(el).color);
  await expect(toggle).toHaveCSS("background-color", neutral);
  await toggle.click();
  await expect(toggle).toHaveCSS("color", ink);
  if (phone) await page.locator(".desk-filter select").first().selectOption({ index: 1 });
  else {
    await page.locator(".desk-filter").getByRole("combobox").first().click();
    await page.locator(".desk-filter").getByRole("option").nth(1).click();
  }
  await expect(toggle).not.toHaveCSS("color", ink);
  await toggle.click();
  await expect(toggle).toContainText(phone ? "(1)" : "1");
  await expect(toggle).not.toHaveCSS("background-color", neutral);
  await expect(toggle).toHaveCSS("background-color", await page.getByTestId("nav-desk").evaluate(el => {
    const probe = document.createElement("span");
    probe.style.backgroundColor = "var(--flat-select)";
    el.append(probe);
    const color = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return color;
  }));
});

for (const width of [390, 768, 1024, 1440]) test(`recent file scrollers at ${width} show whole cards before scrolling`, async ({ page }) => {
  await page.setViewportSize({ width, height: 900 });
  await gotoSynthetic(page, "#/desk");
  const items = page.locator(".desk-cards").first();
  await expect(items).toBeVisible();
  const right = await items.evaluate(el => {
    const end = el.getBoundingClientRect().right;
    return [...el.children].map(child => child.getBoundingClientRect()).filter(box => box.x < end).map(box => end - box.right);
  });
  expect(Math.min(...right)).toBeCloseTo(0, 0);
});

test("the notice for a core of another release stands under the Desk's title, beside an open file too", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 844 });
  const notice = page.getByTestId("version-notice"), box = async (selector: string) => (await page.locator(selector).first().boundingBox())!;
  for (const [hash, content] of [["#/desk", ".desk-cards"], ["#/desk/inbox/quote.pdf", ".desk-files"]] as const) {
    await gotoSynthetic(page, hash, "&core=0.0.1-alpha.1.1");
    await expect(page.locator(content).first()).toBeVisible();
    await expect(notice).toBeVisible();
    const title = await box(".toolbar"), shown = (await notice.boundingBox())!, list = await box(".list-pane");
    expect.soft([shown.x, shown.width], hash).toEqual([title.x, title.width]);
    expect.soft(shown.y, hash).toBeCloseTo(title.y + title.height, 0);
    expect.soft(list.y, hash).toBeCloseTo(shown.y + shown.height, 0);
    expect.soft((await box(".notice-banner")).x, hash).toBe((await box(content)).x);
  }
  const file = await box(".detail-pane"), title = await box(".toolbar");
  expect.soft(file.y).toBeCloseTo(title.y, 0);
  expect.soft(file.height).toBeGreaterThan(800);
});

for (const width of [1024, 1440]) test(`an open file at ${width} leaves the Desk a column and fills the rest, its actions on one line and Close last`, async ({ page }) => {
  await page.setViewportSize({ width, height: 844 });
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  const box = async (selector: string) => (await page.locator(selector).first().boundingBox())!;
  await expect(page.locator(".desk-pdf canvas").first()).toBeVisible();
  await expect(page.locator(".desk-files [aria-current=page]")).toHaveText("quote.pdf");
  const column = await box(".list-pane"), file = await box(".desk-file-bar");
  expect.soft(column.width).toBe(340);
  expect.soft(file.x).toBeCloseTo(column.x + column.width, 0);
  expect.soft(file.x + file.width).toBeGreaterThan(width - 16);
  const actions = await page.locator(".desk-file-bar .file-actions > *").evaluateAll(nodes => nodes.map(el => el.getBoundingClientRect().toJSON()));
  const close = await box(".desk-file-bar .close-button");
  expect.soft(new Set(actions.map(each => each.y)).size).toBe(1);
  expect.soft(Math.max(...actions.map(each => each.right))).toBeLessThanOrEqual(close.x);
});

/** A window's Desk whose inbox holds these files, newest first, each with three versions; `folder` is the title of the goal folder G1. */
async function openDeskWith(page: Page, width: number, paths: readonly string[], hash: string, folder = "보고서") {
  await page.setViewportSize({ width, height: 844 });
  const by = { kind: "person", name: "Owner" };
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["desk"]],
    async onApi(route, url) {
      if (url.pathname === "/api/lina/desk/tree") await route.fulfill({ json: { areas: [], brain: { repo: "brain", entries: [] }, inbox: { repo: "inbox", entries: [
        { path: "G1", kind: "folder", changed_at: 1, goal: { id: "G1", title: folder, started_at: 1, state: "open" } },
        ...paths.map((path, i) => ({ path, kind: "file", size: 90, changed_at: 1_796_400_000 - i, changed_by: by })),
      ] } } });
      else if (url.pathname === "/api/lina/desk/file") await route.fulfill({ body: "첫 줄\n", headers: { ETag: `"${"a".repeat(40)}"` } });
      else if (url.pathname === "/api/lina/desk/history") await route.fulfill({ json: { versions: ["c3", "c2", "c1"].map((commit) => ({ commit, at: 60, author: by, message: "" })) } });
      else return false;
      return true;
    },
  });
  await withToken(page, "token-a", `/app/${hash}`);
}

for (const [width, name] of [[1024, "2026년 하반기 고객 만족도 조사 결과 정리 최종본.md"], [1440, `${"가나다라마바사아자차".repeat(12)}.md`]] as const) test(`a long name on the last recent card at ${width} never makes the window scroll sideways`, async ({ page }) => {
  await openDeskWith(page, width, ["a.md", "b.md", "c.md", name], "#/desk");
  await expect(page.locator(".desk-card")).toHaveCount(4);
  expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBe(0);
});

for (const [width, name] of [[1024, "2026년 하반기 고객 만족도 조사 결과 정리.md"], [1440, `${"가나다라마바사아자차".repeat(5)}.md`]] as const) test(`a long name or folder in an open file's bar at ${width} leaves the size on one line and the name readable`, async ({ page }) => {
  const folder = "분기마다 고객에게 보내는 만족도 조사와 결과 보고서를 한곳에 모아 두는 아주 긴 이름의 목표 ".repeat(3).trim();
  for (const path of [name, `G1/${name}`, "G1/a.md"]) {
    await openDeskWith(page, width, [path], `#/desk/inbox/${path.split("/").map(encodeURIComponent).join("/")}`, folder);
    await expect(page.getByRole("button", { name: "편집", exact: true })).toBeVisible();
    await expect(page.locator(".version-row button")).toHaveCount(3);
    const bar = await page.locator(".desk-file-bar").evaluate((el) => {
      const box = (selector: string) => { const range = document.createRange(); range.selectNodeContents(el.querySelector(selector)!); return range.getBoundingClientRect(); };
      const line = box(".head-line"), title = box(".detail-title"), lineHeight = (selector: string) => parseFloat(getComputedStyle(el.querySelector(selector)!).lineHeight);
      return { lines: Math.round(line.height / lineHeight(".head-line")), titleLines: Math.round(title.height / lineHeight(".detail-title")), titleWidth: title.width, apart: title.right <= line.left, clear: line.right <= box(".file-actions").left, over: el.scrollWidth - el.clientWidth };
    });
    expect.soft(bar, path).toMatchObject({ lines: 1, apart: true, clear: true, over: 0 });
    if (path === "G1/a.md") expect.soft(bar.titleLines, path).toBe(1);
    else expect.soft(bar.titleWidth, path).toBeGreaterThan(120);
  }
});

test("narrow Desk has one sort line and two aligned file lines", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/desk");
  await expect(page.locator(".desk-entry").first()).toBeVisible();
  await page.evaluate(() => document.fonts.ready);
  const boxes = (selector: string) => page.locator(selector).evaluateAll(nodes => nodes.map(el => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const ink = range.getBoundingClientRect();
    return { x: el.getBoundingClientRect().x, left: ink.left, right: ink.right, y: ink.y, height: ink.height };
  }));
  const keys = await boxes(".desk-columns button"), values = await boxes(".desk-entry > *");
  expect(keys).toHaveLength(5);
  for (const [index, key] of keys.entries()) {
    expect.soft(key.y).toBeCloseTo(keys[0].y, 0);
    if (index) expect.soft(key.left).toBeGreaterThan(keys[index - 1].right);
    expect.soft(key.height).toBeLessThan(24);
    expect.soft(values[index].y + values[index].height / 2 > values[0].y + values[0].height / 2 + 1).toBe([1, 3, 4].includes(index));
  }
  expect.soft(values[0].x).toBe(keys[0].x);
  expect.soft(values[1].x).toBe(keys[0].x);
  expect.soft(values[2].right).toBeCloseTo(values[3].right, 0);
  expect.soft(values[2].right).toBeCloseTo(keys[4].right, 0);
  const pin = (await page.locator(".desk-pin").first().boundingBox())!;
  expect.soft(pin.x + pin.width).toBeLessThanOrEqual(values[2].left);
  const gap = await page.locator(".desk-columns").evaluate(el =>
    el.nextElementSibling!.querySelector("h2")!.getBoundingClientRect().top - el.getBoundingClientRect().bottom);
  expect.soft(gap).toBeGreaterThanOrEqual(16);
  await expect.soft(page.getByTestId("view-row").first().locator("svg")).toBeVisible();
});

test("dark PDF previews use dark paper with light ink", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  await expect(page.locator(".desk-pdf canvas").first()).toHaveCSS("filter", /invert\(0\.9/);
});

test("a device that may not approve sees the approval closed and answers an ordinary question as anywhere (lina#1770)", async ({ page }) => {
  for (const width of [390, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/talk/ag-1", `&chat=layout&device=other&width=${width}`);
    const talk = page.getByTestId("agent-talk");
    const approval = talk.locator('.item-card[data-item="l-waiting"]'), question = talk.locator('.item-card[data-item="l-ask"]');
    const approve = approval.getByRole("button", { name: "승인" });
    await expect(approve, `${width}`).toHaveAttribute("aria-disabled", "true");
    await expect(approve).toHaveAccessibleDescription("이 기기에서는 답할 수 없음");
    // The reason is for a screen reader: it takes no room on the screen.
    await expect(approval.getByTestId("refused-why")).toBeHidden();
    const answer = question.getByRole("button", { name: "90일" });
    await expect(answer).not.toHaveAttribute("aria-disabled", "true");
    await answer.click();
    await expect(question.getByRole("button", { name: "90일" })).toHaveCount(0);
    await expect(approve).toBeVisible();
  }
});

test("a refused card inside the thread moves nothing on the screen (lina#1770)", async ({ page }) => {
  for (const width of [390, 1280]) {
    await page.setViewportSize({ width, height: 900 });
    const tops: number[] = [];
    for (const device of ["owner", "other"]) {
      await gotoSynthetic(page, "#/talk/ag-1", `&chat=layout&approvals=two&device=${device}&width=${width}`);
      const talk = page.getByTestId("agent-talk"), approve = talk.locator('.item-card[data-item="l-approved"]').getByRole("button", { name: "승인" });
      if (device === "other") await expect(approve).toHaveAccessibleDescription("이 기기에서는 답할 수 없음");
      else await expect(approve).toBeEnabled();
      await expect(talk.locator('.item-card[data-item="l-waiting"]')).toBeInViewport();
      tops.push((await talk.locator(".talk-form").boundingBox())!.y);
    }
    expect(tops[1], `${width}`).toBe(tops[0]);
  }
});
