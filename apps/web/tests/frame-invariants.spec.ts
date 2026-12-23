import { expect, test } from "@playwright/test";
import { gotoSynthetic, serveCore } from "./helpers";

test.use({ serviceWorkers: "block", reducedMotion: "reduce" });

test("Home groups stay flat and settings family sections are raised", async ({ page }) => {
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/talk", "&chats=demo");
    const groups = page.locator(".goal-group");
    await expect(groups.first()).toBeVisible();
    for (const group of await groups.all()) {
      await expect(group).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
      await expect(group).toHaveCSS("box-shadow", "none");
    }
    for (const [route, selector] of [
      ["todos", ".todo-section > .rows.group-card, .todo-agent"], ["me", ".me-controls, .me-screen .rows"],
      ["settings", ".settings-index .rows"], ["settings/agents", ".settings-page .rows"],
      ["nodes", ".nodes > .rows"], ["scenarios", ".scenario-catalog .empty"],
      ["talk/ag-1/me", ".agent-work .rows"],
    ]) {
      await gotoSynthetic(page, `#/${route}`, "&chats=demo&todos=prepared");
      const sections = page.locator(selector);
      await expect(sections.first(), route).toBeVisible();
      for (const section of await sections.all()) {
        await expect(section).toHaveCSS("background-color", colorScheme === "dark" ? "rgb(36, 42, 47)" : "rgb(255, 255, 255)");
        await expect(section).toHaveCSS("border-radius", "16px");
        await expect(section).toHaveCSS("box-shadow", colorScheme === "dark" ? /inset.*0px 2px 8px|0px 2px 8px.*inset/ : /0px 1px 2px.*0px 3px 10px/);
      }
    }
  }
});

test("the desktop frame keeps its geometry, two shadows and one divider colour", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  for (const colorScheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo");
    const list = page.getByTestId("goal-list");
    await expect(list.locator(".goal-branch").first()).toBeVisible();
    expect(await list.boundingBox()).toEqual({ x: 72, y: 10, width: 340, height: 880 });
    const surface = await list.evaluate(el => {
      const ctx = document.createElement("canvas").getContext("2d")!;
      function alpha(color: string) {
        ctx.clearRect(0, 0, 1, 1);
        ctx.fillStyle = color;
        ctx.fillRect(0, 0, 1, 1);
        return ctx.getImageData(0, 0, 1, 1).data[3] / 255;
      }
      return {
        shadow: getComputedStyle(el.parentElement!, "::before").boxShadow,
        edge: alpha(getComputedStyle(el).getPropertyValue("--edge")),
        frameEdge: alpha(getComputedStyle(el.parentElement!, "::before").boxShadow.match(/^[^(]+\([^)]+\)/)![0]),
        divider: getComputedStyle(el).borderRightColor,
        guide: getComputedStyle(el.querySelector(".goal-row")!, "::before").borderLeftColor,
      };
    });
    expect(surface.edge).toBeCloseTo(0.10, 2);
    expect(surface.frameEdge).toBeCloseTo(colorScheme === "dark" ? 0.22 : 0.10, 2);
    const separator = colorScheme === "dark" ? "rgb(54, 62, 67)" : "rgb(213, 223, 218)";
    expect([surface.divider, surface.guide]).toEqual([separator, separator]);
    expect(surface.shadow).toContain("0px 1px 2px");
    expect(surface.shadow).toContain(colorScheme === "dark" ? "0px 16px 40px -12px" : "0px 12px 32px -12px");
    if (colorScheme === "dark") {
      await expect(page.getByTestId("nav-home")).toHaveCSS("background-color", "rgb(39, 68, 60)");
      await expect(page.getByTestId("nav-home")).toHaveCSS("color", "rgb(170, 214, 199)");
    }
  }
});

for (const width of [390, 768, 1440]) {
  test(`row labels share the page inset at ${width}`, async ({ page }, info) => {
    test.skip(info.project.name !== (width === 390 ? "phone" : "wide"));
    await page.setViewportSize({ width, height: 900 });
    for (const [route, selectors] of [
      ["me", [".person-face > .one-line", ".me-controls .profile-row > span:first-of-type", ".me-screen .row .title"]],
      ["settings", [".settings-head span", ".settings-index .row .title", ".settings-index .row .lines > .sub"]],
      ["scenarios", [".scenario-catalog .empty"]],
      ["desk", [".desk .section-head", ".desk-columns button:first-child", ".desk-tree > li > .desk-row .icon", ".desk-tree > .desk-file-row .desk-name"]],
      ["feed", [".feed-tools button:first-child", ".feed-scroll .empty"]],
    ] as const) {
      if (route === "feed") {
        await serveCore(page);
        await page.goto("/app/#/feed");
      } else await gotoSynthetic(page, `#/${route}`);
      const pane = (await page.locator(".phone-main, .list-pane").boundingBox())!;
      const layered = ["me", "settings", "scenarios"].includes(route);
      const columnInset = layered ? Math.max(0, (pane.width - 850) / 2)
        : route === "feed" && width >= 900 ? Math.max(0, (pane.width - 690) / 2) : 0;
      for (const selector of selectors) {
        const insideCard = layered && selector !== ".settings-head span";
        const edge = pane.x + columnInset + 16 + (insideCard ? 16 : 0);
        const labels = page.locator(selector);
        await expect(labels.first()).toBeVisible();
        if (route === "scenarios") {
          const centers = await labels.evaluateAll(nodes => nodes.map(node => {
            const range = document.createRange();
            range.selectNode(node.lastChild!);
            const box = range.getBoundingClientRect();
            return box.left + box.width / 2;
          }));
          expect.soft(centers.filter(x => Math.abs(x - pane.x - pane.width / 2) > 1), `${route} centred title`).toEqual([]);
          continue;
        }
        const positions = await labels.evaluateAll(nodes => nodes.map(node => {
          if (node instanceof SVGElement) return node.getBoundingClientRect().left;
          const range = document.createRange();
          range.selectNodeContents(node);
          return range.getBoundingClientRect().left;
        }));
        expect.soft(positions.filter(x => Math.abs(x - edge) > 1), `${route} ${selector} expected x=${edge}`).toEqual([]);
      }
    }
  });
}

for (const width of [600, 768, 1440]) {
  test(`search fills the window and leaves the rail usable at ${width}`, async ({ page }, info) => {
    test.skip(info.project.name !== "wide");
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/desk");
    const search = page.getByTestId("search-palette");
    for (const shortcut of [null, "Control+k", "Meta+k"]) {
      if (shortcut) await page.keyboard.press(shortcut);
      else await page.getByTestId("chat-search").click();
      await expect(search.getByRole("textbox")).toBeFocused();
      expect(await search.boundingBox()).toEqual({ x: 72, y: 10, width: width - 82, height: 880 });
      await page.getByTestId("nav-desk").click({ trial: true });
      if (shortcut) await page.keyboard.press("Escape");
      else await page.getByTestId("search-close").click();
      await expect(search).toHaveCount(0);
      await expect(page).toHaveURL(/#\/desk$/);
    }
  });
}

test("the goal list gives a side panel its room and takes it back when the panel closes", async ({ page }) => {
  const list = page.getByTestId("goal-list"), strip = page.getByTestId("goal-strip");
  for (const [width, alone, beside] of [[1728, 340, 340], [1440, 340, 280]] as const) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/talk/ag-1/me", "&chats=demo");
    await expect(page.getByTestId("side-panel")).toHaveAttribute("data-form", "aside");
    expect((await list.boundingBox())!.width).toBe(beside);
    await page.getByTestId("side-close").click();
    await expect(page.getByTestId("side-panel")).toHaveCount(0);
    expect((await list.boundingBox())!.width).toBe(alone);
  }
  await page.setViewportSize({ width: 1024, height: 900 });
  await gotoSynthetic(page, "#/talk/ag-1/me", "&chats=demo");
  await expect(strip).toBeVisible();
  await expect(list).toHaveCount(0);
  await page.getByTestId("side-close").click();
  await expect(list).toBeVisible();
  await expect(strip).toHaveCount(0);
  await gotoSynthetic(page, "#/talk/ag-1/me", "&chats=demo");
  await page.getByTestId("toggle-goals").click();
  await expect(list).toBeVisible();
  await expect(page.getByTestId("toggle-goals")).toBeFocused();
  // Folding it again undoes only that: the list returns with the room.
  await page.getByTestId("toggle-goals").click();
  await expect(strip).toBeVisible();
  await page.getByTestId("side-close").click();
  await expect(list).toBeVisible();
  // A fold and unfold with room to spare leaves nothing behind for the next panel.
  await page.getByTestId("toggle-goals").click();
  await expect(strip).toBeVisible();
  await page.getByTestId("toggle-goals").click();
  await expect(list).toBeVisible();
  await page.getByTestId("talk-panel").click();
  await expect(strip).toBeVisible();
  await expect(page.getByTestId("side-panel")).toHaveAttribute("data-form", "aside");
});

test("a goal's detail beside its thread keeps 320 px", async ({ page }) => {
  for (const width of [900, 1024, 1043, 1121]) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/threads/ag-1/G1", "&chats=demo");
    await page.getByTestId("thread-detail").click();
    const detail = page.getByTestId("detail-pane");
    await expect(detail).toBeVisible();
    await expect.poll(async () => (await detail.boundingBox())!.width, { message: `${width}` }).toBeGreaterThanOrEqual(320);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), `${width}`).toBe(0);
  }
});

test("the person's button opens their page after Settings was left open", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/talk/ag-1");
  await page.getByTestId("nav-preferences").click();
  await expect(page.getByTestId("screen-settings")).toBeVisible();
  await page.getByTestId("nav-home").click();
  await page.getByTestId("nav-settings").click();
  await expect(page.getByTestId("screen-me")).toBeVisible();
  await expect(page.getByTestId("nav-settings")).toHaveAttribute("aria-current", "page");
});

test("a side panel keeps one element and one form once it opens", async ({ page }) => {
  for (const [width, form] of [[900, "aside"], [1024, "aside"], [1042, "aside"], [1043, "aside"], [1120, "aside"], [1121, "aside"], [1440, "aside"]] as const) {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo");
    await page.getByTestId("agent-talk-name").click();
    const panel = page.getByTestId("side-panel");
    await expect(panel, `${width}`).toHaveAttribute("data-form", form);
    // Two frames let a measured width answer the layout it caused.
    const settled = await panel.evaluate(el => new Promise<boolean>(done => {
      let frames = 0;
      const next = () => { if (!el.isConnected) done(false); else if (++frames > 10) done(true); else requestAnimationFrame(next); };
      requestAnimationFrame(next);
    }));
    expect(settled, `${width}`).toBe(true);
    const chat = (await page.locator(".talk-pane").boundingBox())!, side = (await panel.boundingBox())!;
    expect(chat.width, `${width}`).toBeGreaterThanOrEqual(360);
    expect(chat.x + chat.width, `${width}`).toBeLessThanOrEqual(side.x + 1);
  }
});

test("a filtered goal list says whose goals it hides and clears in place", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo");
  const rows = page.getByTestId("goal-list").locator("[data-goal]"), hidden = page.getByTestId("goals-hidden");
  await expect(hidden).toHaveCount(0);
  const all = await rows.count();
  await page.getByRole("button", { name: "Pesk 목표만 보기" }).click();
  await expect(hidden).toContainText(`목표 ${all - await rows.count()}개 숨김`);
  await hidden.getByRole("button", { name: "필터 해제" }).click();
  await expect(rows).toHaveCount(all);
  await expect(hidden).toHaveCount(0);
  await expect(page.locator(".goal-everyone")).toBeFocused();
});

test("the rail marks Home with its pill and leaves the count to the list", async ({ page }) => {
  for (const look of ["", "&look=rail-b", "&look=unknown"]) {
    await gotoSynthetic(page, "#/talk/ag-1", `&todos=prepared${look}`);
    for (const width of [1440, 1024]) {
      await page.setViewportSize({ width, height: 900 });
      await expect(page.locator(".split .app-sidebar")).toBeVisible();
      const home = page.getByTestId("nav-home");
      await expect(home).toHaveAttribute("aria-current", "page");
      await expect(page.getByTestId("home-count")).toHaveCount(0);
      await expect(page.locator(".home-todos small")).toBeVisible();
      const pill = (await home.boundingBox())!;
      const mark = await home.evaluate(el => {
        const bar = getComputedStyle(el, "::before");
        return bar.content !== "none" && parseFloat(bar.width) > 0 && parseFloat(bar.height) > 0;
      });
      expect.soft(mark).toBe(look === "&look=rail-b");
      await expect(home).toHaveCSS("border-radius", "12px");
      expect(pill.width).toBe(42);
    }
  }
});

test("quick-add shares both edges with the task groups at 390", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const form = (await page.locator(".quick-add-form").boundingBox())!;
  const cards = page.locator(".todo-section > .rows");
  await expect(cards.first()).toBeVisible();
  for (const card of await cards.all()) {
    const box = (await card.boundingBox())!;
    expect([box.x, box.x + box.width]).toEqual([form.x, form.x + form.width]);
  }
});

test("Me groups the profile row with its controls", async ({ page }) => {
  await gotoSynthetic(page, "#/me");
  await expect(page.getByTestId("person")).toBeVisible();
  expect(await page.getByTestId("person").evaluate(el => el.closest(".me-controls.group-card") !== null)).toBe(true);
});

test("a current timeline has no new-post prompt", async ({ page }) => {
  await gotoSynthetic(page, "#/feed");
  await expect(page.locator(".feed-post").first()).toBeVisible();
  expect(await page.getByText("새 글", { exact: true }).count()).toBe(0);
});

test("Desk filter shares the search button shape and height", async ({ page }) => {
  await gotoSynthetic(page, "#/desk");
  const search = page.locator(".desk-search-form button[type=submit]");
  const filter = page.locator(".desk-filter-toggle");
  await expect(search).toBeVisible();
  await expect(filter).toHaveClass(/\bsettings-save\b/);
  expect((await filter.boundingBox())!.height).toBe((await search.boundingBox())!.height);
});

test("the rail marks Settings and Nodes on its settings button, Me on the person, and keeps the list's fold button out of other tabs", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/me");
  const rail = page.getByTestId("rail");
  for (const [route, tab] of [["me", "settings"], ["settings", "preferences"], ["nodes", "preferences"], ["settings/device", "preferences"], ["desk", "desk"]]) {
    await gotoSynthetic(page, `#/${route}`);
    await expect(page.getByTestId("toggle-goals")).toHaveCount(0);
    await expect(rail.getByRole("button")).toHaveCount(6);
    const selected = rail.locator("[aria-current=page]");
    await expect(selected).toHaveAttribute("data-testid", `nav-${tab}`);
    expect.soft(await selected.evaluate(el => getComputedStyle(el).backgroundColor), route).not.toBe("rgba(0, 0, 0, 0)");
    expect.soft(await selected.evaluate(el => getComputedStyle(el, "::before").content), route).toBe("none");
  }
  await page.getByTestId("nav-home").click();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await expect(page.getByTestId("toggle-goals")).toHaveAttribute("aria-expanded", "true");
});

for (const width of [768, 1440]) {
  test(`the + menu stands clear of the rail that clips it and starts a to-do with the keyboard alone at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, "#/feed");
    await page.getByTestId("create").focus();
    await page.keyboard.press("Enter");
    const last = page.getByTestId("create-todo"), box = (await last.boundingBox())!;
    expect(await page.evaluate(([x, y]) => document.elementFromPoint(x, y)?.closest("button")?.dataset.testid, [box.x + box.width - 4, box.y + box.height / 2])).toBe("create-todo");
    await page.keyboard.press("ArrowDown");
    await expect(last).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(page.locator(".quick-add-form input").first()).toBeFocused();
    await expect(page.getByTestId("create-menu")).toHaveCount(0);
  });
}

for (const [width, from, entry] of [
  [1440, "#/feed?page=search", "todo"], [768, "#/talk/ag-3/me", "todo"], [768, "#/talk/ag-1/me", "message"],
  [1440, "#/goals/G1", "todo"], [1440, "#/talk", "message"],
  [768, "#/todos?detail=T3", "todo"], [768, "#/todos?chat=ag-1", "todo"], [768, "#/talk/gone", "message"],
] as const) {
  test(`the + menu at ${width}px on ${from} starts a ${entry} with the cursor in its field`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await gotoSynthetic(page, from, "", null);
    await page.getByTestId("create").click();
    await page.getByTestId(`create-${entry}`).click();
    await expect(entry === "todo" ? page.locator(".quick-add-form input").first() : page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
  });
}

test("a new message from a chat that its panel covers opens the chat with the cursor in its field", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 900 });
  await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo");
  await page.getByTestId("talk-panel").click();
  await page.getByTestId("toggle-goals").click();
  await expect(page.getByTestId("goal-list")).toBeVisible();
  await expect(page.getByTestId("side-panel")).toHaveAttribute("data-form", "page");
  await page.getByTestId("create").click();
  await page.getByTestId("create-message").click();
  await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
});

test("a covered message field that redraws during the step back does not lose the cursor", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 900 });
  await gotoSynthetic(page, "#/talk", "&chats=demo");
  await page.getByTestId("goal-talk-0").getByRole("link").click();
  await page.getByTestId("talk-panel").click();
  await page.getByTestId("toggle-goals").click();
  await expect(page.getByTestId("side-panel")).toHaveAttribute("data-form", "page");
  // The browser steps back later than the press. Hold that step, redraw the covered field, then let it go.
  await page.evaluate(() => {
    const held = window as Window & { stepBack?: () => void }, go = history.go.bind(history);
    const nav = (window as unknown as { navigation?: { traverseTo(key: string): unknown } }).navigation, traverse = nav?.traverseTo.bind(nav);
    history.go = (by) => { held.stepBack = () => go(by); };
    if (nav) nav.traverseTo = (key) => { held.stepBack = () => traverse!(key); };
  });
  await page.getByTestId("create").click();
  await page.getByTestId("create-message").click();
  await page.waitForFunction(() => !!(window as Window & { stepBack?: () => void }).stepBack);
  const field = page.locator(".agent-talk-form textarea");
  await field.evaluate((el: HTMLTextAreaElement) => { el.value = "초안"; el.dispatchEvent(new InputEvent("input", { bubbles: true })); });
  await expect(field).toHaveValue("초안");
  await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  await page.evaluate(() => (window as Window & { stepBack?: () => void }).stepBack!());
  await expect(page.getByTestId("side-panel")).toHaveCount(0);
  await expect(page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" })).toBeFocused();
});

test("Search opened by its shortcut closes the + menu", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/feed");
  await page.getByTestId("create").click();
  await expect(page.getByTestId("create-menu")).toBeVisible();
  await page.keyboard.press("Control+k");
  await expect(page.getByTestId("search-palette")).toBeVisible();
  await expect(page.getByTestId("create-menu")).toHaveCount(0);
});

test("unfolding the list beside a panel in a narrow window leaves the kept fold choice alone", async ({ page }) => {
  await page.setViewportSize({ width: 1024, height: 900 });
  await gotoSynthetic(page, "#/talk/ag-1", "&chats=demo");
  const toggle = page.getByTestId("toggle-goals"), list = page.getByTestId("goal-list"), strip = page.getByTestId("goal-strip"), panel = page.getByTestId("side-panel");
  await toggle.click();
  await expect(strip).toBeVisible();
  await page.getByTestId("talk-panel").click();
  await expect(panel).toBeVisible();
  await toggle.click();
  await expect(list).toBeVisible();
  await toggle.click();
  await expect(strip).toBeVisible();
  // Unfolded by hand, then widened past the squeeze: the kept choice decides again.
  await toggle.click();
  await expect(list).toBeVisible();
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(strip).toBeVisible();
  await page.setViewportSize({ width: 1024, height: 900 });
  await page.keyboard.press("Escape");
  await expect(panel).toHaveCount(0);
  await expect(strip).toBeVisible();
  await page.reload();
  await expect(strip).toBeVisible();
});

test("Desk opens with a large title, search, recent cards and sortable columns before tools", async ({ page }) => {
  await gotoSynthetic(page, "#/desk");
  const title = page.getByTestId("screen-title");
  await expect(title).toHaveText("데스크");
  await expect(title).toHaveCSS("font-size", "23px");
  await expect(page.locator(".desk-search input")).toBeVisible();
  await expect(page.locator(".desk-search + .desk-recent .canon-ref").first()).toBeVisible();
  const columns = page.locator(".desk-recent + .desk-scroll .desk-columns");
  await expect(columns.getByRole("button")).toHaveCount(5);
  await expect(columns).toHaveCSS("border-top-width", "1px");
  await expect(page.locator(".desk-scroll + [data-testid=desk-views] .view-list")).toBeVisible();
  await expect(page.locator(".desk .underline-tabs, .desk .group-card")).toHaveCount(0);
  const toggle = page.locator(".desk-filter-toggle"), selects = page.locator(".desk-filter select");
  await toggle.press("Enter");
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  await expect(selects).toHaveCount(2);
  const [value] = await selects.first().selectOption({ index: 1 });
  await toggle.press("Space");
  await expect(selects).toHaveCount(0);
  await expect(toggle).toContainText("(1)");
  await toggle.click();
  await expect(selects.first()).toHaveValue(value);
});

test("task grouping uses the Feed switch and keeps keyboard selection", async ({ page }) => {
  await gotoSynthetic(page, "#/todos", "&todos=prepared");
  const tabs = page.locator(".todo-head .underline-tabs").getByRole("radio");
  await expect(tabs).toHaveCount(2);
  await expect(tabs.first()).toHaveAttribute("aria-checked", "true");
  await tabs.first().press("ArrowRight");
  await expect(tabs.last()).toBeFocused();
  await expect(tabs.last()).toHaveAttribute("aria-checked", "true");
  await expect(page.getByTestId("todo-group-today")).toHaveCount(0);
  await tabs.first().click();
  await expect(page.getByTestId("todo-group-today")).toBeVisible();
});

test("Scenarios returns to Me from a desktop direct link", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await gotoSynthetic(page, "#/scenarios");
  await page.getByTestId("back").click();
  await expect(page.getByTestId("screen-me")).toBeVisible();
});
