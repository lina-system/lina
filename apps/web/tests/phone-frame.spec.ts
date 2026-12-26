import { expect, test } from "@playwright/test";
import { drawnContrast, findClippedText, gotoSynthetic, LIST_ROUTES, serveCore, settledAnimations, withToken, settingsWarned } from "./helpers";
import { SYNTHETIC_OWNER } from "../src/fixtures/synthetic";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("page headers follow the content column and share a surface", async ({ page }) => {
  for (const width of page.viewportSize()!.width === 390 ? [390] : [768, 1024, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    let surface: string | undefined;
    for (const [route, content] of [
      ["desk", ".desk-search input"], ["feed", ".feed-post"], ["me", ".person-face"],
      ["settings", ".settings-groups"], ["settings/agents", ".settings-page .rows"],
      ["nodes", ".nodes .group-card"], ["scenarios", ".scenario-catalog .empty"], ["scenarios/one", ".scenario-detail .empty"],
      ["todos", ".quick-add-form"], ["talk/ag-1", ".agent-talk"], ["threads/ag-1/G1", ".thread-title"],
      ["desk/inbox/quote.pdf", width >= 900 ? ".desk-files" : ".file-path"],
    ]) {
      await gotoSynthetic(page, `#/${route}`, `&chats=demo&todos=prepared&width=${width}`);
      const body = page.locator(content).first(), header = page.locator(".toolbar, .navbar").first();
      await expect(body).toBeVisible();
      await settledAnimations(page);
      const color = await header.evaluate(el => getComputedStyle(el).backgroundColor);
      surface ??= color;
      expect.soft(color, `${width} ${route}`).toBe(surface);
      const conversation = route.startsWith("talk/") || route.startsWith("threads/");
      const title = (await header.locator(conversation ? ".talk-head, .thread-title" : "[data-testid=screen-title]").boundingBox())!;
      // The wide Feed header spans the page instead of its reading column.
      // Me's title stands at the wide pane's edge. Beside the settings menu the title starts 20px into the page's own header.
      const side = page.locator(".settings-side"), menu = await side.count() ? await side.boundingBox() : null;
      const edge = route === "feed" && width >= 900 ? (await page.locator(".list-pane").boundingBox())!.x + 16 : menu ? menu.x + menu.width + 20 : route === "me" && width >= 900 ? (await header.boundingBox())!.x + 20 : (await body.boundingBox())!.x;
      const back = await header.evaluate(el => el.querySelector(".chat-back")?.getBoundingClientRect().toJSON());
      if (conversation) {
        expect.soft(back?.x + back?.width, `${width} ${route}`).toBeLessThanOrEqual(title.x);
        continue;
      }
      if (route.startsWith("scenarios") && width >= 900) {
        const page = (await header.boundingBox())!.x;
        expect.soft(back?.x, `${width} ${route} Back`).toBeCloseTo(page + 8, 0);
        expect.soft(title.x, `${width} ${route}`).toBeCloseTo(page + 60, 0);
        continue;
      }
      expect.soft(title.x, `${width} ${route}`).toBeCloseTo(Math.max(edge, back ? back.x + back.width + 8 : 0), 0);
    }
  }
});

test("the phone's to-dos dot clears its glyph and the tablet rail has one toggle icon", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/feed", "&todos=prepared");
  const icon = (await page.getByTestId("nav-todos").locator("svg").boundingBox())!;
  expect.soft((await page.getByTestId("todos-dot").boundingBox())!.x - icon.x - icon.width).toBeGreaterThanOrEqual(2);
  await page.setViewportSize({ width: 768, height: 844 });
  await gotoSynthetic(page, "#/talk", "&chats=demo");
  const toggle = page.getByTestId("toggle-goals");
  const shape = await toggle.locator("svg").innerHTML();
  await page.getByTestId("nav-desk").click();
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect.soft(await toggle.locator("svg").innerHTML()).toBe(shape);
});

test("search groups and long titles clear the header and use the full row", async ({ page }) => {
  for (const width of page.viewportSize()!.width === 390 ? [390] : [768, 1024, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    await gotoSynthetic(page, "#/?page=search", `&chats=demo&todos=many&finished=many&chat=long&width=${width}`);
    const bar = page.locator(".search-bar"), palette = page.getByTestId("search-palette");
    await expect(palette.getByRole("textbox")).toBeFocused();
    const field = (await palette.getByRole("textbox").boundingBox())!, head = (await bar.boundingBox())!;
    expect.soft(head.width).toBe((await palette.boundingBox())!.width);
    expect.soft(head.y + head.height - field.y - field.height).toBeGreaterThanOrEqual(12);
    const goals = palette.locator('[data-kind="goal"]');
    await expect(goals.first()).toBeVisible();
    expect.soft(await palette.getByRole("heading").allTextContents()).toEqual(["에이전트", "목표"]);
    expect.soft(await goals.evaluateAll(rows => rows.every(row => {
      const title = row.querySelector(".title")!;
      return title.getBoundingClientRect().left === row.getBoundingClientRect().left && title.scrollWidth <= title.clientWidth;
    }))).toBe(true);
  }
});

test("secondary headers start with Back before the title across widths", async ({ page }) => {
  for (const width of page.viewportSize()!.width === 390 ? [390] : [768, 1024, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    // On a phone to-dos are a tab, which has no Back.
    for (const route of ["nodes", "settings/device", "scenarios", "settings", "settings/agents", ...(width === 390 ? [] : ["todos"]), "desk/inbox/quote.pdf"]) {
      await gotoSynthetic(page, `#/${route}`, `&width=${width}`);
      const head = page.locator(".navbar, .toolbar").first();
      await expect(head.getByTestId("screen-title")).toBeVisible();
      await settledAnimations(head);
      // The settings menu holds the one way back beside its pages, so a page's own header starts at its title.
      const beside = width >= 900 && /^(nodes|settings)/.test(route);
      if (beside) {
        await expect.soft(head.getByTestId("back"), `${width} ${route}`).toHaveCount(0);
        const way = (await page.locator(".settings-side").getByTestId("settings-back").boundingBox())!;
        expect.soft([way.width, way.height], `${width} ${route}`).toEqual([44, 44]);
        continue;
      }
      expect.soft(await head.evaluate(el => {
        const back = el.querySelector("[data-testid=back]");
        const title = el.querySelector("h1")!;
        if (!back || el.querySelector("button, a") !== back) return false;
        const b = back.getBoundingClientRect(), t = title.getBoundingClientRect();
        return !!(back.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING)
          && b.width === 44 && b.height === 44 && b.right <= t.left && b.top < t.bottom && t.top < b.bottom;
      }), `${width} ${route}`).toBe(true);
    }
  }
});

test("secondary Back walks the settings path one level at a time", async ({ page }) => {
  for (const width of page.viewportSize()!.width === 390 ? [390] : [768, 1024, 1440]) {
    await page.setViewportSize({ width, height: 844 });
    await gotoSynthetic(page, "#/me", `&width=${width}`);
    await page.getByTestId("me-settings").click();
    await page.getByTestId("index-agents").getByRole("link").click();
    await expect(page.getByTestId("setting-page")).toBeVisible();
    if (width >= 900) {
      // The menu stays beside the page, and its header leads back to Me.
      await page.getByTestId("settings-back").click();
      await expect(page.getByTestId("screen-me")).toBeVisible();
      continue;
    }
    await expect(page.getByTestId("back")).toBeVisible();
    await page.getByTestId("back").click();
    await expect(page.getByTestId("screen-settings")).toBeVisible();
    await page.getByTestId("back").click();
    await expect(page.getByTestId("screen-me")).toBeVisible();
  }
});

test("phone secondary pages keep tabs usable and the last row above the bar", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 360 });
  for (const [route, selector] of [
    ["settings/agents", ".settings-page .row"], ["me?page=profile", "[data-testid=profile-settings]"],
    ["nodes?page=join", "[data-testid=node-invite]"], ["talk/ag-1/me", ".agent-work .row"],
  ]) {
    await gotoSynthetic(page, `#/${route}`);
    await page.addStyleTag({ content: ":root { --safe-bottom: 34px }" });
    const last = page.locator(selector).last(), bar = page.getByTestId("tab-bar");
    await expect(last).toBeVisible();
    await expect(bar).toBeVisible();
    await settledAnimations(page);
    const top = (await bar.boundingBox())!.y;
    const bottom = await last.evaluate(el => {
      const owner = el.closest(".phone-page-body, .phone-main, .side-body")!;
      owner.scrollTop = owner.scrollHeight;
      return el.getBoundingClientRect().bottom;
    });
    expect(bottom, route).toBeLessThanOrEqual(top - 11);
    await bar.getByTestId("nav-desk").click();
    await expect(page.getByTestId("screen-desk")).toBeVisible();
  }
});

test("phone Desk keeps sort labels and arrows on one line at 390", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/desk");
  const buttons = page.locator(".desk-columns button");
  await expect(buttons).toHaveCount(5);
  await page.evaluate(() => document.fonts.ready);
  for (const button of await buttons.all()) {
    await button.click();
    await expect(button).toHaveAttribute("aria-pressed", "true");
    expect(await buttons.evaluateAll(elements => {
      const top = elements[0].getBoundingClientRect().top;
      return elements.every(el => {
        const range = document.createRange();
        range.selectNodeContents(el);
        const box = el.getBoundingClientRect();
        return box.top === top && box.right <= innerWidth && el.scrollWidth <= el.clientWidth
          && range.getBoundingClientRect().height <= parseFloat(getComputedStyle(el).lineHeight);
      });
    })).toBe(true);
  }
});

test("Feed editor uses one field border and a filled publish button in its header", async ({ page, browserName }) => {
  await gotoSynthetic(page, "#/feed");
  await page.getByRole("button", { name: "글쓰기" }).click();
  const field = page.getByRole("textbox", { name: "글쓰기" });
  await expect(field).toBeVisible();
  const box = page.locator(".feed-field"), count = box.locator(".feed-count");
  const border = () => box.evaluate(el => {
    const style = getComputedStyle(el);
    const sample = document.createElement("span");
    sample.style.color = el.matches(":focus-within") ? "var(--accent)" : "var(--field-line)";
    el.parentElement!.append(sample);
    sample.style.boxShadow = el.matches(":focus-within") ? "0 0 0 3px color-mix(in srgb, var(--accent) 18%, transparent)" : "none";
    const { color, boxShadow } = getComputedStyle(sample);
    const matches = [style.borderColor === color, style.borderWidth, style.outlineStyle, style.boxShadow === boxShadow];
    sample.remove();
    return matches;
  });
  expect.soft(await border()).toEqual([true, "1px", "none", true]);
  await field.focus();
  await settledAnimations(page);
  expect.soft(await border()).toEqual([true, "1px", "none", true]);
  // The frame around the text and its count is the only one.
  await expect.soft(field).toHaveCSS("box-shadow", "none");
  await expect.soft(field).toHaveCSS("outline-style", "none");
  if (browserName === "chromium") {
    await page.emulateMedia({ forcedColors: "active" });
    await expect.soft(box).toHaveCSS("outline-style", "solid");
    await page.emulateMedia({ forcedColors: "none" });
  }
  const header = page.locator("header").filter({ has: page.getByRole("heading", { name: "글쓰기" }) });
  const send = header.getByRole("button", { name: "게시" });
  const phone = page.viewportSize()!.width < 900;
  const fill = () => send.evaluate(el => {
    const sample = document.createElement("span");
    sample.style.cssText = "background: var(--accent-fill); color: var(--on-accent)";
    el.after(sample);
    const want = getComputedStyle(sample), got = getComputedStyle(el);
    const result = [got.backgroundColor === want.backgroundColor, got.color === want.color, got.opacity];
    sample.remove();
    return result;
  });
  await expect(send).toBeDisabled();
  expect.soft(await fill()).toEqual(phone ? [false, false, "1"] : [true, true, "0.45"]);
  await field.fill("기타 연습");
  await expect(send).toBeEnabled();
  expect.soft(await fill()).toEqual([true, true, "1"]);
  await expect(send).toHaveClass(/\bsettings-save\b/);
  const back = (await header.getByRole("button", { name: "뒤로" }).boundingBox())!;
  const action = (await send.boundingBox())!;
  const title = (await header.getByRole("heading", { name: "글쓰기" }).boundingBox())!;
  await expect(header.locator(".toolbar-tools")).toContainText("게시");
  if (phone) {
    expect(title.x).toBeCloseTo(Math.max((await box.boundingBox())!.x, back.x + back.width + 8), 0);
    expect([action.y, action.height]).toEqual([back.y, back.height]);
  } else {
    const pane = (await page.locator(".list-pane").boundingBox())!;
    expect.soft(back.x).toBeCloseTo(pane.x + 8, 0);
    expect.soft(title.x).toBeCloseTo(back.x + back.width + 8, 0);
    expect.soft(action.x + action.width).toBeCloseTo(pane.x + pane.width - 16, 0);
    expect.soft([action.y, action.height]).toEqual([back.y + 2, 40]);
    const { width, height } = (await box.boundingBox())!;
    expect.soft([width, height]).toEqual([520, 148]);
  }
  const frame = (await box.boundingBox())!, text = (await field.boundingBox())!, counter = (await count.boundingBox())!;
  expect.soft(counter.y).toBeGreaterThanOrEqual(text.y + text.height);
  expect.soft(frame.x + frame.width - counter.x - counter.width).toBeCloseTo(17, 0);
  expect.soft(frame.y + frame.height - counter.y - counter.height).toBeCloseTo(17, 0);
  const alarmed = () => count.evaluate(el => {
    const sample = document.createElement("span");
    sample.style.color = "var(--error-text)";
    el.after(sample);
    const same = getComputedStyle(el).color === getComputedStyle(sample).color;
    sample.remove();
    return same;
  });
  await field.fill("가".repeat(500));
  await expect(count).toHaveText("500 / 500");
  expect.soft(await alarmed()).toBe(false);
  await expect(send).toBeEnabled();
  await field.fill("가".repeat(501));
  await expect(count).toHaveText("501 / 500");
  await expect(field).toHaveValue("가".repeat(501));
  await expect(field).toHaveAttribute("aria-invalid", "true");
  expect.soft(await alarmed()).toBe(true);
  await expect(send).toBeDisabled();
  // The form refuses it too; a published post would close this page and fail the steps below.
  await page.locator("#feed-compose").evaluate((form: HTMLFormElement) => form.requestSubmit());
  expect(action.x).toBeGreaterThan(back.x + back.width);
  await field.fill("");
  await page.locator('input[type=file]').setInputFiles("../docs/design/prototype/studio.jpg");
  await expect(send).toBeEnabled();
  const remove = page.getByRole("button", { name: "사진 빼기" });
  const image = page.getByRole("img", { name: "사진" });
  await expect(image).toBeVisible();
  const photo = (await image.boundingBox())!, corner = (await remove.boundingBox())!;
  expect(Math.abs(corner.x + corner.width - photo.x - photo.width)).toBeLessThanOrEqual(12);
  expect(Math.abs(corner.y - photo.y)).toBeLessThanOrEqual(12);
  await remove.click();
  await expect(image).toHaveCount(0);
  await expect(send).toBeDisabled();
});

test("Feed publishes only in the synthetic timeline, above earlier posts", async ({ page }) => {
  const compose = page.getByRole("button", { name: "글쓰기" });
  await serveCore(page);
  await page.goto("/app/#/feed");
  await expect(page.getByTestId("screen-feed")).toBeVisible();
  await expect(compose).toHaveCount(0);
  await gotoSynthetic(page, "#/feed");
  await expect(compose).toBeVisible();
  await page.locator(".feed-scroll").evaluate(el => { el.scrollTop = el.scrollHeight; });
  await compose.click();
  const send = page.getByRole("button", { name: "게시" });
  await expect(send).toBeDisabled();
  const body = page.getByRole("textbox", { name: "글쓰기" });
  await body.fill("  ");
  await expect(send).toBeDisabled();
  await body.fill("창가의 기타");
  await send.click();
  const first = page.locator(".feed-post").first();
  await expect(first).toContainText("창가의 기타");
  await expect(first).toBeInViewport();
  await expect(first.locator("strong")).toHaveText(SYNTHETIC_OWNER.name);
  await expect(first.locator(".mark-person")).toBeVisible();
  await page.getByRole("radio", { name: "아티클" }).click();
  await expect(page.locator(".feed-story").first()).toBeVisible();
  if (page.viewportSize()!.width >= 900) {
    await expect(compose).toHaveCount(0);
    await page.getByRole("radio", { name: "타임라인" }).click();
  }
  await compose.click();
  const photo = page.locator('input[type=file][accept="image/*"]');
  await photo.setInputFiles("web/src/fixtures/person.png");
  await expect(page.getByRole("img", { name: "사진" })).toHaveAttribute("src", /^blob:/);
  await send.click();
  await expect(first.getByRole("img", { name: "사진" })).toBeVisible();
  await expect(page.locator(".feed-post").nth(1)).toContainText("창가의 기타");
  await page.reload();
  await expect(first).toBeVisible();
  await expect(page.getByText("창가의 기타")).toHaveCount(0);
});

test("Feed compose stays in the header above phone tabs and pushes a full page", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/feed");
  const compose = page.locator(".navbar").getByRole("button", { name: "글쓰기" });
  await expect(compose).toBeVisible();
  const button = (await compose.boundingBox())!;
  expect(button.y + button.height).toBeLessThan((await page.getByTestId("tab-bar").boundingBox())!.y);
  await compose.click();
  const editor = page.locator('[data-frame=page]').filter({ has: page.getByRole("textbox", { name: "글쓰기" }) });
  await expect(editor).toBeVisible();
  await settledAnimations(page);
  expect(await editor.boundingBox()).toEqual({ x: 0, y: 0, width: 390, height: 844 });
  await expect(page.getByTestId("tab-bar")).toHaveCount(0);
  await editor.getByRole("button", { name: "뒤로" }).click();
  await expect(editor).toHaveCount(0);
  await expect(compose).toBeVisible();
  await compose.click();
  await expect(editor).toBeVisible();
  await page.goBack();
  await expect(editor).toHaveCount(0);
  await expect(compose).toBeVisible();
});

test("Feed annotations follow one selected paragraph and dismiss outside or on Escape", async ({ page }, info) => {
  await gotoSynthetic(page, "#/feed/a/studio");
  const reader = page.locator(".feed-reader"), sections = reader.locator("section");
  await expect(sections.first()).toBeVisible();
  const actions = reader.locator("button:visible, summary:visible");
  await expect(actions).toHaveCount(0);
  await sections.first().locator("p").click();
  await expect(actions).toHaveText(["밑줄 해제", "메모"]);
  await sections.nth(1).locator("p").click();
  await expect(actions).toHaveText(["밑줄", "메모"]);
  await page.keyboard.press("Escape");
  await expect(actions).toHaveCount(0);
  await sections.first().locator("p").focus();
  await expect(actions).toHaveText(["밑줄 해제", "메모"]);
  // WebKit moves focus to buttons with Option-Tab, as Safari does by default.
  await page.keyboard.press(info.project.name.includes("webkit") ? "Alt+Tab" : "Tab");
  await expect(sections.first().locator("button")).toBeFocused();
  await reader.locator("h2").click();
  await expect(actions).toHaveCount(0);
});

test("Feed aligns the new-post control with the list and the reply line with its face", async ({ page }) => {
  async function checkColumn() {
    const pane = (await page.locator(".feed-list").boundingBox())!;
    for (const element of await page.locator(".feed-tools, .feed-new, .feed-scroll").all()) {
      const box = (await element.boundingBox())!;
      expect.soft(box.width).toBe(Math.min(pane.width, 690));
      expect.soft(box.x + box.width / 2).toBeCloseTo(pane.x + pane.width / 2, 0);
    }
  }
  await gotoSynthetic(page, "#/feed?view=timeline", "&feed=new");
  const fresh = page.getByRole("button", { name: "새 글", exact: true });
  await expect(fresh).toBeVisible();
  await checkColumn();
  expect.soft((await fresh.boundingBox())!.width).toBe((await page.locator(".feed-scroll").boundingBox())!.width);
  const divider = (await fresh.locator("span").boundingBox())!;
  const post = (await page.locator(".feed-post").first().boundingBox())!;
  expect([divider.x, divider.width]).toEqual([post.x, post.width]);
  const strand = page.locator(".feed-strand:has(+ .feed-strand)").first();
  expect.soft(await strand.evaluate(el => {
    const face = el.querySelector(".mark")!.getBoundingClientRect();
    return Math.abs(face.left + face.width / 2 - el.getBoundingClientRect().left - parseFloat(getComputedStyle(el, "::after").left));
  })).toBeLessThanOrEqual(1);
  await fresh.click();
  await expect(fresh).toHaveCount(0);
  await page.getByRole("radio", { name: "아티클" }).click();
  await expect(page.getByText("지난번 이후")).toBeVisible();
  await checkColumn();
  await expect(page.locator(".feed-list button")).toHaveText(["타임라인", "아티클"]);
  await page.locator(".feed-story").first().click();
  await expect(page.locator(".feed-copy u")).toBeVisible();
  await expect(page.locator(".feed-comment > div")).not.toBeEmpty();
});

test("pushed screens put one title beside Back and keep frame targets tappable", async ({ page }) => {
  test.skip(page.viewportSize()?.width !== 390);
  await gotoSynthetic(page, "#/desk");
  const pin = page.locator(".desk-pin").first();
  await expect(pin).toBeVisible();
  expect.soft(await pin.evaluate(el => Math.min(el.clientHeight, el.clientWidth))).toBeGreaterThanOrEqual(44);
  for (const route of ["desk/inbox/quote.pdf", "settings", "settings/alerts", "nodes", "scenarios", "talk/ag-1/me"]) {
    await gotoSynthetic(page, `#/${route}`);
    const head = page.locator(".navbar:visible").first();
    await expect(head.getByRole("heading"), route).toHaveCount(1);
    expect.soft(await head.evaluate(el => {
      const title = el.querySelector("h1,h2"), button = el.querySelector("button");
      return title && button && title.getBoundingClientRect().left >= button.getBoundingClientRect().right
        && title.clientHeight <= parseFloat(getComputedStyle(title).lineHeight)
        && Math.min(button.clientHeight, button.clientWidth) >= 44;
    }), route).toBe(true);
  }
});

test("the four tabs and pushed screens share a header surface and keep their body surfaces", async ({ page }) => {
  test.skip(page.viewportSize()?.width !== 390);
  for (const [route, content] of [
    ["", ".goal-list"], ["feed", ".feed-list"], ["feed?view=articles", ".feed-list"],
    ["desk", ".desk"], ["me", ".me-screen"], ["todos", ".todos"], ["settings", ".settings-index"],
    ["settings/alerts", ".settings-page"], ["nodes", ".nodes"], ["scenarios", ".scenario-catalog"],
    ["me?page=profile", ".phone-page-body"], ["me?page=notices", ".phone-page-body"], ["nodes?page=join", ".node-form"],
    ["talk/ag-1/automations", ".side-body"], ["talk/ag-1/settings", ".side-body"], ["talk/ag-1/notebook", ".side-body"],
    ["desk/inbox/quote.pdf", ".desk-file"], ["talk/ag-1", ".agent-talk"], ["talk/ag-1/me", ".side-body"],
    ["threads/ag-1/G1", ".agent-talk"], ["items/T2", ".detail"],
  ]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo");
    const screen = page.locator(content).first();
    await expect(screen).toBeVisible();
    const colors = await screen.evaluate(el => {
      const frame = el.closest(".phone-page, .stack")!;
      const surface = (element: Element) => getComputedStyle(element).backgroundColor;
      return { header: surface(frame.querySelector("header")!), body: [surface(frame), surface(el.parentElement!), surface(el)]
        .filter(color => color !== "rgba(0, 0, 0, 0)") };
    });
    const layered = ["me", "todos", "settings", "settings/alerts", "nodes", "scenarios"].includes(route);
    const ground = await page.locator("body").evaluate(el => getComputedStyle(el).backgroundColor);
    expect.soft(colors.header, route).toBe(ground);
    expect.soft([...new Set(colors.body)], route).toEqual([layered ? "rgb(248, 248, 248)" : ground]);
  }
});

test("the phone bar and Search keep the glass opacity floor in either theme", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/desk");
    for (const control of ["tab-bar", "chat-search"]) {
      const { alpha, blur } = await page.getByTestId(control).evaluate(el => {
        const style = getComputedStyle(el), ctx = document.createElement("canvas").getContext("2d")!;
        ctx.fillStyle = style.backgroundColor;
        ctx.fillRect(0, 0, 1, 1);
        return { alpha: ctx.getImageData(0, 0, 1, 1).data[3], blur: [style.backdropFilter, style.getPropertyValue("-webkit-backdrop-filter")].some(value => value?.includes("blur")) };
      });
      expect(alpha).toBeGreaterThanOrEqual(Math.round(255 * (!blur ? 0.94 : colorScheme === "light" ? 0.82 : 0.72)));
    }
  }
});

test("the last row clears the full phone bar at scroll end, including the safe area", async ({ page }) => {
  test.skip(page.viewportSize()?.width !== 390);
  await page.setViewportSize({ width: 390, height: 420 });
  for (const [route, rows] of [["", ".goal-group"], ["desk", ".desk-tree .desk-row"], ["desk/inbox/quote.pdf", ".desk-pdf canvas"], ["settings", ".settings-index .row"], ["todos", ".todos .list-section"]]) {
    await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=many&finished=many");
    await page.addStyleTag({ content: ":root { --safe-bottom: 34px }" });
    const last = page.locator(rows).last();
    await expect(last).toBeVisible();
    // Same-tab navigation can retain the compact bar. Measure the full bar at the top.
    await page.locator(".phone-main").evaluate(el => { el.scrollTop = 0; });
    await expect(page.getByTestId("sidebar")).not.toHaveAttribute("data-shrunk", "");
    const bar = (await page.getByTestId("tab-bar").boundingBox())!;
    const padding = await page.locator(".phone-main").evaluate(el => {
      el.scrollTop = el.scrollHeight;
      return parseFloat(getComputedStyle(el).paddingBottom);
    });
    expect.soft(await last.evaluate(el => el.getBoundingClientRect().bottom), route).toBeLessThanOrEqual(bar.y - 11);
    expect.soft(padding, route).toBe(bar.height + 34 + 12 + 12);
  }
});

test("phone controls and compact rows keep their gaps and empty labels align", async ({ page }) => {
  test.skip(page.viewportSize()?.width !== 390);
  async function gap(before: string, after: string, px: number) {
    const top = await page.locator(before).first().evaluate(el => el.getBoundingClientRect().bottom);
    const bottom = await page.locator(after).first().evaluate(el => el.getBoundingClientRect().top);
    expect.soft(bottom - top, `${before} to ${after}`).toBe(px);
  }
  await gotoSynthetic(page, "#/", "&chats=demo");
  await gap(".navbar", ".goal-filters button", 12);
  await gap(".goal-filters button", ".home-todos", 12);
  await gap(".goal-agent-title", ".talk-preview-line", 4);
  await gap(".goal-agent", ".goal-branch", 4);
  await gotoSynthetic(page, "#/me");
  await gap(".navbar", ".person-face", 12);
  await gap(".person-face", ".me-screen .settings-head", 16);
  await gap(".me-screen .settings-head", ".me-screen .rows", 8);
  await gap(".me-column", ".me-column + .me-column", 16);
  await gotoSynthetic(page, "#/me?page=profile");
  await gap(".phone-page .navbar", ".profile-rows", 12);
  await gotoSynthetic(page, "#/talk/ag-1/automations");
  await gap(".phone-page .navbar", ".agent-work > :first-child", 16);
  await gotoSynthetic(page, "#/desk");
  await gap(".navbar", ".desk-search input", 12);
  await gotoSynthetic(page, "#/desk/inbox/quote.pdf");
  await expect(page.locator(".file-actions a")).toBeVisible();
  await gap(".file-actions", ".desk-preview", 12);
  const starts: number[] = [];
  await serveCore(page);
  for (const view of ["timeline", "articles"]) {
    await page.goto(`/app/#/feed?view=${view}`);
    starts.push(await page.locator(".feed-scroll .empty").evaluate(el => el.getBoundingClientRect().left));
  }
  await gotoSynthetic(page, "#/scenarios");
  const emptyCard = page.locator(".scenario-catalog .empty");
  starts.push(await emptyCard.evaluate(el => el.getBoundingClientRect().left));
  expect(starts).toEqual([16, 16, 16]);
  expect(await emptyCard.evaluate(el => {
    const range = document.createRange();
    range.selectNode(el.lastChild!);
    const title = range.getBoundingClientRect(), card = el.getBoundingClientRect();
    return Math.abs(title.left + title.width / 2 - card.left - card.width / 2);
  })).toBeLessThanOrEqual(1);
});

test("list tabs paint the accent over the bottom rule", async ({ page }) => {
  for (const route of ["feed", "feed?view=articles", "todos"]) {
    await gotoSynthetic(page, `#/${route}`);
    const tabs = page.locator(".underline-tabs[role=radiogroup]");
    await expect(tabs).toBeVisible();
    const rule = await tabs.evaluate(el => {
      const active = el.querySelector("[aria-checked=true]")!;
      const line = getComputedStyle(active, "::after");
      return {
        divider: getComputedStyle(el).boxShadow.includes("inset"),
        bottom: el.getBoundingClientRect().bottom - active.getBoundingClientRect().bottom + parseFloat(line.bottom),
        height: line.height, color: line.backgroundColor === getComputedStyle(active).color,
      };
    });
    expect(rule, route).toEqual({ divider: true, bottom: 0, height: "2px", color: true });
  }
});

test("shared icons keep their painted width when resized and motion follows the device preference", async ({ page }) => {
  await gotoSynthetic(page, "#/talk", "&chats=demo");
  const icon = page.locator(".goal-everyone svg");
  for (const size of [16, 20, 24]) {
    const stroke = await icon.evaluate((svg, px) => {
      svg.style.width = svg.style.height = `${px}px`;
      const style = getComputedStyle(svg.firstElementChild!);
      const scale = style.vectorEffect === "non-scaling-stroke" ? 1 : svg.getBoundingClientRect().width / 24;
      return parseFloat(style.strokeWidth) * scale;
    }, size);
    expect(stroke, `${size}px`).toBeCloseTo(1.4, 2);
  }
  for (const reducedMotion of ["no-preference", "reduce"] as const) {
    await page.emulateMedia({ reducedMotion });
    const times = await page.locator(".goal-fold").first().evaluate(el => {
      const toast = document.body.appendChild(document.createElement("div"));
      toast.className = "toast";
      const times = [getComputedStyle(el.querySelector("svg")!).transitionDuration, getComputedStyle(toast).animationDuration];
      toast.remove();
      return times;
    });
    expect(times).toEqual(reducedMotion === "reduce" ? ["0s", "0s"] : ["0.16s", "0.24s"]);
  }
});

// Text ranges omit leading. A border, filled control or icon paints to the element edge.
const roles = { inset: 16, "control-gap": 12, "list-start": 12, "heading-before": 20, "heading-after": 8 };
for (const width of [390, 768, 1024, 1440]) {
  test(`painted row gaps follow their role at ${width}`, async ({ page }, info) => {
    const phone = width < 900;
    test.skip(width === 390 ? !info.project.name.startsWith("phone") : info.project.name !== "wide");
    await page.setViewportSize({ width, height: width === 390 ? 844 : 900 });
    const head = phone ? ".navbar" : ".toolbar";
    async function open(path: string) {
      await gotoSynthetic(page, `#/${path}`, "&chats=demo&todos=prepared");
      await page.evaluate(() => document.fonts.ready);
    }
    /** `role` is a shared gap by name, or the pixels a screen of its own rhythm keeps. */
    async function gap(from: string, to: string, role: keyof typeof roles | number) {
      const { distance, token: held } = await page.evaluate(({ from, to, role }) => {
        function edge(selector: string) {
          const text = selector.startsWith("@");
          const el = document.querySelector(text ? selector.slice(1) : selector);
          if (!el) throw new Error(`Missing ${selector} on ${location.hash}`);
          if (!text) return el.getBoundingClientRect();
          const range = document.createRange();
          range.selectNodeContents(el);
          return range.getBoundingClientRect();
        }
        return {
          distance: edge(to).top - edge(from).bottom,
          token: typeof role === "number" ? role : parseFloat(getComputedStyle(document.documentElement).getPropertyValue(`--${role}`)),
        };
      }, { from, to, role });
      const token = typeof role === "number" ? role : held;
      if (typeof role !== "number") expect(token).toBe(roles[role]);
      expect.soft(Math.abs(distance - token), `${width} ${from} → ${to}: ${distance}px, --${role}`).toBeLessThanOrEqual(1);
    }
    await open("");
    await gap(phone ? head : ".goals-head", ".goal-everyone + button", "control-gap");
    await gap(".goal-everyone", ".home-todos", "list-start");
    await open("todos");
    if (!phone) await gap(".goal-everyone", ".home-todos", "list-start");
    await gap(head, ".quick-add-form", "control-gap");
    await gap(".quick-add-form", ".todo-head", "control-gap");
    await gap(".todo-head", "@.todo-section h3", "heading-before");
    await gap("@.todo-section h3", ".todo-section .rows", "heading-after");
    await gap(".todo-section .rows", "@.todo-section + .todo-section h3", "heading-before");
    await open("desk");
    await expect(page.getByTestId("desk-views")).toBeVisible();
    if (phone) {
      await gap(head, ".desk-search input", "control-gap");
      await gap(".desk-search input", "@.desk-recent h2", "heading-before");
      await gap("@.desk-recent h2", ".desk-cards > *", "heading-after");
      await gap(".desk-cards > *", ".desk-columns", "heading-before");
      await gap(".desk-scroll", "@[data-testid=desk-views] h2 span", "heading-before");
      await gap("@[data-testid=desk-views] h2 span", ".view-list", "heading-after");
      await gap(".desk-columns", "@.desk-table h2 span", "heading-before");
      await gap("@.desk-table h2 span", ".desk-tree .desk-row", "heading-after");
      await gap(".desk-tree", "@.desk-table .list-section + .list-section h2 span", "heading-before");
    } else {
      // A window's Desk is drawn with its own rhythm: 14 px between blocks, and group names in 34 px rows of the table.
      await gap(head, ".desk-search input", 16);
      await gap(".desk-search input", ".desk-recent h2", 14);
      await gap(".desk-recent h2", ".desk-cards > *", 4);
      await gap(".desk-cards > *", ".desk-columns", 14);
      await gap(".desk-columns", ".desk-table h2", 0);
      await gap(".desk-table h2", ".desk-tree .desk-row", 0);
      await gap(".desk-tree", ".desk-table .list-section + .list-section h2", 0);
      await gap(".desk-scroll", "[data-testid=desk-views] h2", 0);
      await gap("[data-testid=desk-views] h2", ".view-list", 0);
      for (const label of await page.locator(".desk-table h2, [data-testid=desk-views] h2").all()) expect.soft((await label.boundingBox())!.height).toBeCloseTo(34, 0);
    }
    await open("desk/inbox/quote.pdf");
    await gap(head, phone ? "@.file-path" : ".desk-files", phone ? "control-gap" : 15);
    await serveCore(page);
    for (const view of ["articles", "timeline"]) {
      await page.goto(`/app/#/feed?view=${view}`);
      await expect(page.locator(".feed-scroll .empty")).toBeVisible();
      await page.evaluate(() => document.fonts.ready);
      if (phone) await gap(head, "@.feed-tools button", "control-gap");
      else {
        const [bar, tab] = [(await page.locator(head).boundingBox())!, (await page.locator(".feed-tools button").first().boundingBox())!];
        expect.soft([tab.y - bar.y - bar.height, tab.height]).toEqual([4, 44]);
      }
      await gap(".feed-tools", ".feed-scroll .empty", "list-start");
      await expect(page.locator(".feed-scroll .empty")).toHaveCSS("height", "44px");
    }
    await open("settings");
    if (phone) await gap(head, ".settings-search", "control-gap");
    await gap(phone ? ".settings-search" : head, "@.settings-head span", phone ? "heading-before" : 20);
    for (const index of [1, 2, 3]) {
      const group = `.settings-group:nth-child(${index})`;
      await gap(`@${group} .settings-head span`, `${group} .rows`, "heading-after");
      if (index > 1) await gap(`.settings-group:nth-child(${index - 1}) .rows`, `@${group} .settings-head span`, phone ? "heading-before" : 16);
    }
    await gotoSynthetic(page, "#/settings", "&settings=models-down", null);
    await expect(page.locator(".settings-note")).toBeVisible();
    await gap(".settings-note", "@.settings-head span", "heading-before");
    await serveCore(page, settingsWarned);
    await page.goto("/app/#/settings");
    await expect(page.locator(".settings-warning")).toHaveCount(2);
    await page.evaluate(() => document.fonts.ready);
    await gap(phone ? ".settings-search" : head, ".settings-warnings", phone ? "control-gap" : 20);
    await gap(".settings-warning", ".settings-warning + .settings-warning", phone ? "control-gap" : 8);
    await expect(page.locator(".settings-warnings")).toHaveCSS("padding-block", phone ? "12px" : "14px");
    await gap(".settings-warnings", "@.settings-head span", phone ? "heading-before" : 16);
    await open("nodes");
    if (phone) {
      await gap(head, ".node-bar button", "control-gap");
      await gap(".node-bar button", "@.nodes .settings-head span", "heading-before");
    } else await gap(head, "@.nodes .settings-head span", 20);
    await gap("@.nodes .settings-head span", ".nodes .rows", "heading-after");
    await open("scenarios");
    await expect(page.locator(".scenario-catalog .empty")).toBeVisible();
    await gap(head, ".scenario-catalog .empty", phone ? "list-start" : "heading-before");
    await expect(page.locator(".scenario-catalog .empty")).toHaveCSS("height", phone ? "180px" : "178px");
    await open("talk/ag-1/me");
    if (!phone) {
      const face = (await page.locator(".side-head .side-agent .mark").boundingBox())!;
      const close = (await page.getByTestId("side-close").boundingBox())!;
      expect(face.y + face.height / 2).toBeCloseTo(close.y + close.height / 2);
    }
    await gap(phone ? ".phone-page .navbar" : ".side-head", ".agent-person", "inset");
    await gap(".agent-person", "@.agent-work h3", "control-gap");
    await gap("@.agent-work h3", ".agent-work .rows", "control-gap");
    await gap(".agent-person + section .rows", "@.agent-person + section + section h3", "control-gap");
    await gap("@.agent-person + section + section h3", ".agent-person + section + section .rows", "control-gap");
    await open("talk/ag-1");
    await gap(head, ".talk-waiting", "control-gap");
    if (!phone) {
      await open("threads/ag-1/G1");
      await gap(".goals-head", ".goal-everyone + button", "control-gap");
      await gap(".goal-everyone", ".home-todos", "list-start");
    }
    await open("?page=search");
    await gap(".search-bar", "@.search-heading h2", "heading-before");
    await gap("@.search-heading h2", ".search-heading + li .search-row", "heading-after");
    await page.locator(".search-bar input").fill("Pesk");
    await expect(page.locator(".search-chips")).toBeVisible();
    await gap(".search-bar", ".search-chips [aria-checked=true]", "control-gap");
    await gap(".search-chips [aria-checked=true]", "@.search-heading h2", "heading-before");
    await gap("@.search-heading h2", ".search-heading + li .search-row", "heading-after");
  });
}

for (const place of ["me-quick", "profile-menu"]) test(`a refused notification setting is announced also after the focus moved on in ${place}`, async ({ page }) => {
  let refuse!: () => void;
  const held = new Promise<void>((resolve) => { refuse = resolve; });
  await serveCore(page, { routes: [...LIST_ROUTES, ["settings"]], onApi: async (route, url) => {
    if (url.pathname !== "/api/lina/settings" || route.request().method() !== "PATCH") return false;
    await held;
    await route.fulfill({ status: 422, json: { error: { code: "invalid", message: "refused" } } });
    return true;
  } });
  await withToken(page, "token", "/app/#/me");
  if (place === "profile-menu") await page.getByTestId("person").click();
  const at = page.getByTestId(place), toggle = at.getByTestId("notification-switch"), next = place === "me-quick" ? page.getByTestId("person") : at.getByTestId("bell");
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  const sent = page.waitForRequest((request) => request.method() === "PATCH");
  await toggle.click();
  await sent;
  await next.focus();
  await expect(at.getByRole("alert")).toHaveCount(0);
  refuse();
  await expect(at.getByRole("alert")).toHaveText("refused");
  await expect(next).toBeFocused();
  await toggle.focus();
  await next.focus();
  await expect(at.getByRole("alert")).toHaveCount(0);
  await expect(at.getByText("refused")).toBeVisible();
});

for (const place of ["me-quick", "profile-menu"]) test(`a notification setting that failed says why in red and keeps its name and switch in place in ${place}`, async ({ page }) => {
  const refusal = "This setting can only be changed from a registered device, so nothing was saved. Check this device in the list of devices. " + "reference".repeat(12);
  let unreadable = false;
  await serveCore(page, { routes: [...LIST_ROUTES, ["settings"]], onApi: async (route, url) => {
    if (url.pathname !== "/api/lina/settings") return false;
    if (route.request().method() === "PATCH") await route.fulfill({ status: 422, json: { error: { code: "invalid", message: refusal } } });
    else if (unreadable) await route.fulfill({ status: 500, json: {} });
    else return false;
    return true;
  } });
  await withToken(page, "token", "/app/#/me");
  const at = page.getByTestId(place), toggle = at.getByTestId("notification-switch"), why = at.locator(".profile-reason");
  const open = async () => { if (place === "profile-menu") await page.getByTestId("person").click(); };
  // The name's box fills what the row leaves free, so its text is measured.
  const places = () => toggle.evaluate((row) => [...row.querySelectorAll("span")].map((part) => { const text = document.createRange(); text.selectNodeContents(part); const box = (part.matches(".switch") ? part : text).getBoundingClientRect(), at = row.getBoundingClientRect(); return [box.x - at.x, box.y - at.y, box.width, box.height].map(Math.round); }));
  const knobAt = () => toggle.locator(".switch").evaluate(async (el) => {
    await Promise.allSettled(el.getAnimations({ subtree: true }).map((move) => move.finished));
    return new DOMMatrix(getComputedStyle(el, "::after").transform).m41;
  });
  const reasonIsRed = async (text: string) => {
    const reason = why.getByText(text);
    await expect(reason).toBeVisible();
    expect(await reason.evaluate((el) => { const red = el.parentElement!.appendChild(document.createElement("i")); red.style.color = "var(--red-text)"; const same = getComputedStyle(red).color === getComputedStyle(el).color; red.remove(); return same; })).toBe(true);
    expect(await drawnContrast(reason, { bare: true })).toBeGreaterThanOrEqual(4.5);
    expect(await findClippedText(at)).toEqual([]);
    expect(await at.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  };
  await open();
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  const before = await places(), onAt = await knobAt();
  expect(onAt).toBeGreaterThan(0);
  await toggle.click();
  await reasonIsRed(refusal);
  // Announced where it was pressed, and no longer once the focus is elsewhere.
  await expect(at.getByRole("alert")).toHaveText(refusal);
  await (place === "me-quick" ? page.getByTestId("person") : at.getByTestId("bell")).focus();
  await expect(at.getByRole("alert")).toHaveCount(0);
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  expect(await places()).toEqual(before);

  unreadable = true;
  await page.goto("/app/#/me");
  await page.reload();
  await open();
  await reasonIsRed("읽기 실패");
  await expect(toggle).toBeDisabled();
  await expect(at.getByRole("switch")).toHaveCount(0);
  const unread = await places();
  expect(unread.map(([x, , width]) => [x, width])).toEqual(before.map(([x, , width]) => [x, width]));
  // The knob of an unread setting stands in the middle, neither on nor off.
  expect(await knobAt()).toBe(onAt / 2);
  // Without a word for its state, the name stands level with the switch.
  const [name, knob] = unread.map(([, y, , height]) => y + height / 2);
  expect(Math.abs(name - knob)).toBeLessThanOrEqual(1);
  unreadable = false;
  await at.getByRole("button", { name: "다시 시도" }).click();
  await expect(toggle).toHaveAttribute("aria-checked", "true");
  await expect(toggle).toBeFocused();
});

test("the phone Me tab keeps its unread and presence dots off the letter in light and dark", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/feed", "&chats=demo");
    const tab = page.getByTestId("nav-settings");
    const bell = tab.getByTestId("bell-dot"), presence = tab.getByTestId("tab-presence");
    await expect(bell).toBeVisible();
    await expect(presence).toHaveAttribute("data-tone", "online");
    await page.evaluate(() => document.fonts.ready);
    await settledAnimations(page);
    const check = async (state: string) => {
      const m = await tab.evaluate((el) => {
        const rect = (r: DOMRect) => ({ left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height });
        const overlaps = (a: DOMRect, b: DOMRect) => a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
        const mark = el.querySelector<HTMLElement>(".tab-face .mark")!;
        const bellEl = el.querySelector<HTMLElement>("[data-testid=bell-dot]")!;
        const presenceEl = el.querySelector<HTMLElement>("[data-testid=tab-presence]")!;
        const range = document.createRange();
        range.selectNodeContents(mark.firstChild!);
        const letter = range.getBoundingClientRect();
        const b = bellEl.getBoundingClientRect(), p = presenceEl.getBoundingClientRect(), t = el.getBoundingClientRect();
        return {
          letter: rect(letter), bell: rect(b), presence: rect(p), tab: rect(t),
          bellHitsLetter: overlaps(b, letter), presenceHitsLetter: overlaps(p, letter),
          dotsOverlap: overlaps(b, p),
          bellInside: b.left >= t.left && b.right <= t.right && b.top >= t.top && b.bottom <= t.bottom,
          presenceInside: p.left >= t.left && p.right <= t.right && p.top >= t.top && p.bottom <= t.bottom,
        };
      });
      const label = `${colorScheme} ${state} ${JSON.stringify(m)}`;
      expect(m.bellHitsLetter, label).toBe(false);
      expect(m.presenceHitsLetter, label).toBe(false);
      expect(m.dotsOverlap, label).toBe(false);
      expect(m.bell.bottom < m.presence.top, label).toBe(true);
      expect(m.bell.width >= 5 && m.bell.height >= 5, label).toBe(true);
      expect(m.presence.width >= 5 && m.presence.height >= 5, label).toBe(true);
      expect(m.tab.width >= 44 && m.tab.height >= 44, label).toBe(true);
      expect(m.bellInside && m.presenceInside, label).toBe(true);
    };
    await check("normal");
    const scroller = page.locator(".feed-scroll");
    if (await scroller.count()) {
      await scroller.evaluate((el) => { el.scrollTop = 120; el.dispatchEvent(new Event("scroll", { bubbles: true })); });
      await expect(page.getByTestId("sidebar")).toHaveAttribute("data-shrunk", "");
      await settledAnimations(page);
      await check("shrunk");
    }
  }
});

test("a device's agent form stays inside a 160 px high window with every agent and close reachable", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await gotoSynthetic(page, `#/settings/device/${encodeURIComponent("모래톱")}`);
  await page.getByTestId("node-keeper-edit").click();
  const sheet = page.getByTestId("node-action-sheet");
  await expect(sheet).toHaveAttribute("data-step", "keeper");
  await page.setViewportSize({ width: 1280, height: 160 });
  const box = (await sheet.boundingBox())!;
  expect([box.y >= 0, box.y + box.height <= 160], JSON.stringify(box)).toEqual([true, true]);
  const radios = await sheet.getByRole("radio").all();
  expect(radios.length).toBeGreaterThanOrEqual(2);
  for (const radio of radios) {
    await radio.scrollIntoViewIfNeeded();
    await expect(radio).toBeInViewport();
    const hit = await radio.evaluate((el) => {
      const r = el.getBoundingClientRect();
      const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return top === el || el.contains(top);
    });
    expect(hit, `radio covered: ${await radio.textContent()}`).toBe(true);
  }
  const close = page.getByTestId("node-close");
  await expect(close).toBeInViewport();
  const closeHit = await close.evaluate((el) => {
    const r = el.getBoundingClientRect();
    const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return top === el || el.contains(top);
  });
  expect(closeHit, "close button covered").toBe(true);
  const next = sheet.locator('[role="radio"][aria-checked="false"]').first();
  const nextName = (await next.textContent())!.trim();
  await next.scrollIntoViewIfNeeded();
  await next.click();
  await expect(sheet).toHaveCount(0);
  await expect(page.getByTestId("node-keeper")).toContainText(nextName);
});
