import { expect, test, type Page } from "@playwright/test";
import { APP, drawnContrast, expectCounts, expectVisible, findClippedText, gotoSynthetic, onTop, phoneViewport, settledAnimations, stripTop } from "./helpers";

test("답장 sits beside the timestamp and brightens with its message on desktop", async ({ page }) => {
  await gotoSynthetic(page, "#/talk/ag-1", "", null);
  const group = page.locator(".talk-group.is-agent").first();
  const reply = group.getByRole("button", { name: "답장", exact: true });
  await expect(reply).toHaveText("답장");
  const time = group.getByTestId("talk-time");
  await expect(time).toHaveCSS("font-size", phoneViewport(page) ? "13px" : "12px");
  await expect(reply).toHaveCSS("font-size", phoneViewport(page) ? "13px" : "12px");
  const t = (await time.boundingBox())!, r = (await reply.boundingBox())!;
  expect(r.x).toBeGreaterThanOrEqual(t.x + t.width);
  expect(Math.abs(r.y + r.height / 2 - t.y - t.height / 2)).toBeLessThan(1);
  // Muted by color at rest, never by opacity, so the word keeps text contrast before the pointer arrives.
  await page.mouse.move(0, 0);
  await expect(reply).toHaveCSS("opacity", "1");
  expect(await drawnContrast(reply, { bare: true })).toBeGreaterThanOrEqual(4.5);
  if (phoneViewport(page)) {
    expect(await reply.evaluate(el => {
      const { x, y, width, height } = el.getBoundingClientRect();
      return [-21.9, 21.9].every(dx => [-21.9, 21.9].every(dy =>
        document.elementFromPoint(x + width / 2 + dx, y + height / 2 + dy) === el));
    })).toBe(true);
  } else {
    const rest = await reply.evaluate(el => getComputedStyle(el).color);
    await group.getByTestId("talk-reply").first().hover();
    await expect(reply).not.toHaveCSS("color", rest);
    await page.mouse.move(0, 0);
    await expect(reply).toHaveCSS("color", rest);
    await reply.focus();
    await expect(reply).not.toHaveCSS("color", rest);
  }
});

test.describe("accent fill contrast", () => {
  test.use({ serviceWorkers: "block" });
  for (const colorScheme of ["light", "dark"] as const) {
    test.describe(colorScheme, () => {
      test.use({ colorScheme });

      test("the owner's bubble reaches 4.5:1", async ({ page }) => {
        await gotoSynthetic(page, "#/talk/ag-1", "", null);
        const bubble = page.getByTestId("talk-mine").first().locator(".talk-bubble");
        await bubble.waitFor();
        expect(await drawnContrast(bubble)).toBeGreaterThanOrEqual(4.5);
      });

      const pick = (page: Page, name: string) => page.locator(".view-chips").getByRole("button", { name, exact: true });
      const selectFirst = async (page: Page) => {
        await gotoSynthetic(page, "#/views/view_3f9a1c20b7de", "", null);
        const chip = pick(page, "1");
        await chip.click();
        await expect(chip).toHaveAttribute("aria-pressed", "true");
        await expect(chip).not.toHaveAttribute("aria-busy", "true");
        return chip;
      };

      test("a selected filter reaches 4.5:1 on the page", async ({ page }) => {
        await gotoSynthetic(page, "#/views/view_7c2e91a04b6d", "", null);
        const filter = page.getByRole("button", { name: /^Waiting/ });
        await filter.click();
        await expect(filter).toHaveAttribute("aria-pressed", "true");
        await settledAnimations(filter);
        expect(await drawnContrast(filter, { bare: true })).toBeGreaterThanOrEqual(4.5);
      });

      test("a selected chip reaches 4.5:1", async ({ page }) => {
        const chip = await selectFirst(page);
        await page.mouse.move(0, 0);
        await settledAnimations(chip);
        expect(await drawnContrast(chip)).toBeGreaterThanOrEqual(4.5);
      });

      test("a selected chip under the pointer reaches 4.5:1", async ({ page }) => {
        const [selected, other] = [await selectFirst(page), pick(page, "2")];
        await expect(other).toHaveAttribute("aria-pressed", "false");
        await expect(other).toBeEnabled();
        await selected.hover();
        await settledAnimations(selected);
        expect(await drawnContrast(selected)).toBeGreaterThanOrEqual(4.5);
        if (await page.evaluate(() => matchMedia("(hover: hover)").matches)) {
          const [fill, rest] = await Promise.all([selected.evaluate((el) => getComputedStyle(el).backgroundColor), other.evaluate((el) => getComputedStyle(el).backgroundColor)]);
          await other.hover();
          await settledAnimations(other);
          const hovered = await other.evaluate((el) => getComputedStyle(el).backgroundColor);
          expect(hovered !== rest && hovered !== fill).toBe(true);
        }
      });

      test("a rule's remove button reaches 4.5:1", async ({ page }) => {
        await gotoSynthetic(page, "#/settings/advanced", "", null);
        const remove = page.getByTestId("rule").first().getByRole("button", { name: / 삭제$/ });
        await remove.waitFor();
        expect(await drawnContrast(remove, { bare: true })).toBeGreaterThanOrEqual(4.5);
      });
    });
  }
});

test.describe("drawn design", () => {
  test.use({ serviceWorkers: "block" });
  const monitor = "#/talk/ag-1/automations/00000000-0000-4000-8000-0000000a0003";
  for (const hash of ["#/talk/ag-1", monitor, "#/todos", "#/goals/G2", "#/items/T3", "#/settings", "#/settings/alerts", "#/settings/advanced", "#/nodes"]) {
    test(`every corner on ${hash} is square or one of the radii`, async ({ page }) => {
      await gotoSynthetic(page, hash, hash === monitor ? "&cards=demo" : "");
      if (hash === monitor) {
        await page.getByTestId("monitor-card").waitFor({ state: "attached" });
        await page.getByTestId("automation-detail").waitFor();
      }
      const report = await page.evaluate(() => {
        const probe = document.body.appendChild(document.createElement("div"));
        const allowed = new Set(["0px"]);
        for (const name of ["row", "ctl", "block", "box", "bubble", "item", "frame", "menu", "card", "face", "round", "pill"]) { probe.style.borderTopLeftRadius = `var(--r-${name})`; allowed.add(getComputedStyle(probe).borderTopLeftRadius); }
        probe.remove();
        const corners = ["borderTopLeftRadius", "borderTopRightRadius", "borderBottomRightRadius", "borderBottomLeftRadius"] as const;
        const bad = new Set<string>();
        let seen = 0;
        for (const el of document.querySelectorAll<HTMLElement>("#app *:not(svg *)")) { const s = getComputedStyle(el); seen += 1; for (const c of corners) if (!allowed.has(s[c])) bad.add(`${el.tagName.toLowerCase()}.${el.className}: ${s[c]}`); }
        return { allowed: allowed.size, seen, bad: [...bad] };
      });
      expect(report.allowed).toBe(13);
      expect(report.seen).toBeGreaterThan(20);
      expect(report.bad).toEqual([]);
    });
  }

  // Each page waits for the rows that arrive with a later read; the access rows hold the selects the app draws itself.
  // Beside the settings menu a second line stands 3px under the title, between 12px of padding; a row of selects keeps 60px.
  for (const [hash, late, count] of [["#/settings", "index-history", 8], ["#/settings/devices", "row", 5], ["#/settings/history", "history-row", 4], ["#/settings/advanced", "runner-access", 6]] as const) {
    test(`a settings row is at least 52 px tall on ${hash}, and one with a second line about 60 px`, async ({ page }) => {
      await gotoSynthetic(page, hash);
      await expect(page.getByTestId(late).first()).toBeVisible();
      const rows = await page.locator(".settings .rows > .row").evaluateAll((all) => all.filter((row) => row.getClientRects().length > 0).map((row) => {
        const lines = row.querySelector(".lines"), sub = lines?.querySelector(".sub");
        const single = [lines?.querySelector(".title"), sub].every((line) => line && line.getBoundingClientRect().height < 30);
        return { height: row.getBoundingClientRect().height, two: Boolean(sub) && single, selects: row.querySelector("select") !== null };
      }));
      const beside = await page.locator(".settings-side").count() > 0;
      expect(rows.length).toBeGreaterThanOrEqual(count);
      expect(Math.min(...rows.map((row) => row.height))).toBeGreaterThanOrEqual(52);
      for (const { height, selects } of rows.filter((row) => row.two)) expect(Math.abs(height - (beside && !selects ? 63 : 60))).toBeLessThanOrEqual(1);
    });
  }

  for (const [hash, first] of [["#/settings", ".settings-head"], ["#/nodes", ".nodes .group-card"]] as const) {
    test(`at 900 px ${hash} starts 24 px after the 280 px settings menu`, async ({ page }) => {
      await page.setViewportSize({ width: 900, height: 800 });
      await gotoSynthetic(page, hash);
      const menu = (await page.locator(".settings-side").boundingBox())!;
      expect(menu.width).toBe(280);
      expect(Math.abs((await page.locator(first).first().boundingBox())!.x - menu.x - menu.width - 24)).toBeLessThanOrEqual(1);
    });
  }

  test("the first cards of two settings columns share one top line, with or without a title above", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    for (const hash of ["#/settings/connections", "#/settings/devices", "#/settings/default-runner", "#/settings/advanced"]) {
      await gotoSynthetic(page, hash);
      const columns = page.locator(".settings-column");
      await expect(columns).toHaveCount(2);
      const card = ":is(.group-card, .settings-card, .settings-facts, .settings-notice)";
      const tops = await Promise.all([0, 1].map(async (at) => (await columns.nth(at).locator(card).first().boundingBox())!.y));
      expect(Math.abs(tops[0] - tops[1]), hash).toBeLessThanOrEqual(0.5);
    }
  });

  test("the totals beside the nodes start level with the title of the list", async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await gotoSynthetic(page, "#/nodes");
    const title = (await page.locator(".nodes .settings-head").boundingBox())!, total = (await page.getByTestId("nodes-summary").locator("> div").first().boundingBox())!;
    expect(total.x).toBeGreaterThan(title.x + title.width);
    expect(Math.abs(total.y - title.y)).toBeLessThanOrEqual(0.5);
  });

  test("the page links its manifest and touch icon and asks to open as an app", async ({ page, request }) => {
    await page.goto(APP);
    expect((await (await request.get(await page.locator('link[rel="manifest"]').evaluate((l: HTMLLinkElement) => l.href))).json()).display).toBe("standalone");
    expect((await request.get(await page.locator('link[rel="apple-touch-icon"]').evaluate((l: HTMLLinkElement) => l.href))).headers()["content-type"]).toBe("image/png");
    for (const name of ["apple-mobile-web-app-capable", "mobile-web-app-capable"]) await expect(page.locator(`meta[name="${name}"]`)).toHaveAttribute("content", "yes");
  });
});

test.describe("phone head", () => {
  test.use({ serviceWorkers: "block" });
  const bar = (page: Page) => page.locator(".navbar").evaluate((el) => { const b = el.getBoundingClientRect(); const s = parseFloat(getComputedStyle(el).paddingTop); return { top: b.top + s, bottom: b.bottom, height: b.height - s }; });

  for (const colorScheme of ["light", "dark"] as const) {
    test.describe(`at 390 ${colorScheme}`, () => {
      test.skip(({ viewport }) => (viewport?.width ?? 0) > 500, "phone layout only");
      test.use({ colorScheme });

      test("the conversation window and the screens the sidebar opens have one head height, 56-60 px", async ({ page }) => {
        const heights: number[] = [];
        for (const hash of ["#/talk/ag-1", "#/todos", "#/desk", "#/settings"]) { await gotoSynthetic(page, hash); await expectCounts([[page.getByTestId("screen-title"), 1]]); heights.push((await bar(page)).height); }
        expect(heights.every((h) => h >= 56 && h <= 60) && new Set(heights).size === 1).toBe(true);
      });

      test("the window's picture is 36-40 px with room above and below it, and the name is one step over the body", async ({ page }) => {
        await gotoSynthetic(page, "#/talk/ag-1");
        await expectCounts([[page.getByTestId("screen-title"), 1]]);
        const [head, mark] = [await bar(page), (await page.locator(".navbar .talk-head > .mark").boundingBox())!];
        expect(mark.height >= 36 && mark.height <= 40 && mark.width === mark.height && mark.y - head.top >= 8 && head.bottom - (mark.y + mark.height) >= 8).toBe(true);
        expect(await page.evaluate(() => ({ name: parseFloat(getComputedStyle(document.querySelector(".navbar .talk-head > h1")!).fontSize), body: parseFloat(getComputedStyle(document.querySelector(".stack")!).fontSize) }))).toEqual({ name: 18, body: 16 });
      });

      test("the conversation is on screen and the card is absent", async ({ page }) => {
        await gotoSynthetic(page, "#/talk/ag-1");
        await expectCounts([[page.getByTestId("screen-title"), 1], [page.getByTestId("agent-card"), 0], [page.getByText("에이전트 · 목표"), 0]]);
        await expectVisible(page.getByTestId("agent-talk"));
      });
    });
  }
});

test.describe("bottom strip and detail frame", () => {
  test.use({ serviceWorkers: "block" });
  const field = (page: Page) => page.getByTestId("agent-talk").getByRole("textbox", { name: "메시지" });
  const keyboard = (page: Page, px: number) => page.evaluate((inset) => document.documentElement.style.setProperty("--keyboard-inset", `${inset}px`), px);
  const drawnLines = (page: Page, scroller: string) =>
    page.locator(scroller).evaluate((box) => {
      const [view, bottom] = [box.getBoundingClientRect(), box.getBoundingClientRect().top + box.clientHeight];
      const lines: { text: string; top: number; bottom: number }[] = [];
      for (const el of box.querySelectorAll("*")) {
        const r = el.getBoundingClientRect();
        if (!r.height || ![...el.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && n.textContent!.trim())) continue;
        const [top, end] = [Math.max(r.top, view.top), Math.min(r.bottom, bottom)];
        if (end > top) lines.push({ text: el.textContent!.trim().slice(0, 40), top, bottom: end });
      }
      return { lines: lines.sort((a, b) => a.bottom - b.bottom), view: { top: view.top, bottom } };
    });

  test("at 390 the strip covers no line of a goal's page at any scroll", async ({ page }, info) => {
    test.skip((page.viewportSize()?.width ?? 0) > 500, "phone layout only");
    await gotoSynthetic(page, "#/goals/G2", "&live=down", "연결 중");
    const body = page.locator(".phone-main[data-frame=page]");
    await expectVisible(body.getByTestId("screen-goal"));
    const strip = (await page.locator(".bottombar").boundingBox())!;
    expect(strip.height).toBe(44);
    const end = await body.evaluate((el) => el.scrollHeight - el.clientHeight);
    for (const at of [0, Math.floor(end / 2), end]) {
      await body.evaluate((el, top) => el.scrollTo({ top, behavior: "instant" }), at);
      const { lines, view } = await drawnLines(page, ".phone-main[data-frame=page]");
      const last = lines[lines.length - 1];
      info.annotations.push({ type: "coords", description: `scroll ${at}: strip ${strip.y}-${strip.y + strip.height}, page view ${view.top}-${view.bottom}, last drawn line "${last.text}" ${last.top}-${last.bottom}` });
      expect(last.bottom, `scroll ${at}: ${last.text}`).toBeLessThanOrEqual(strip.y);
    }
    await page.screenshot({ path: info.outputPath("page-strip-390.png") });
  });

  test("at 1280 the head's 연결 중 covers no line of a goal's detail at any scroll", async ({ page }, info) => {
    test.skip((page.viewportSize()?.width ?? 0) <= 500, "wide layout only");
    await gotoSynthetic(page, "#/goals/G2", "&live=down", "연결 중");
    const pane = page.getByTestId("detail-pane");
    await expectVisible(pane.getByTestId("screen-goal"));
    const [head, end] = [(await page.getByTestId("freshness-line").boundingBox())!, await pane.evaluate((el) => el.scrollHeight - el.clientHeight)];
    for (const at of [0, end]) {
      await pane.evaluate((el, top) => el.scrollTo({ top, behavior: "instant" }), at);
      const { lines, view } = await drawnLines(page, "[data-testid=detail-pane]");
      info.annotations.push({ type: "coords", description: `scroll ${at}: word ${head.y}-${head.y + head.height}, pane view ${view.top}-${view.bottom}, first drawn line "${lines[0].text}" ${lines[0].top}` });
      for (const line of lines) expect(line.top, line.text).toBeGreaterThanOrEqual(head.y + head.height);
      expect(view.bottom).toBeLessThanOrEqual(page.viewportSize()!.height);
    }
    await page.screenshot({ path: info.outputPath("detail-head-1280.png") });
  });

  for (const colorScheme of ["light", "dark"] as const) {
    test.describe(`at 390 ${colorScheme}`, () => {
      test.skip(({ viewport }) => (viewport?.width ?? 0) > 500, "phone layout only");
      test.use({ colorScheme });

      for (const inset of [0, 300]) {
        // The composer, whose field stands above its row of tools on a phone, ends right above the strip.
        const assertFieldGap = async (page: Page, top: number) => {
          await expect(field(page)).toBeVisible();
          const box = (await page.locator(".agent-talk-form").boundingBox())!;
          expect(top - (box.y + box.height) >= 6 && top - (box.y + box.height) <= 14).toBe(true);
          expect(await onTop(page, ".agent-talk-form textarea")).toBe(true);
        };

        test(`a quiet head draws no strip and the field sits at the bottom (keyboard ${inset}px)`, async ({ page }, info) => {
          await gotoSynthetic(page, "#/talk/ag-1");
          await expectVisible(page.getByTestId("talk-mine").first());
          await keyboard(page, inset);
          expect(await page.locator(".bottombar").evaluate((b) => getComputedStyle(b).display)).toBe("none");
          expect(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--bottom-strip").trim())).toBe("0px");
          await assertFieldGap(page, await stripTop(page));
          await page.locator(".phone-main").evaluate((m) => (m.scrollTop = m.scrollHeight));
          const [last, bar] = [(await page.getByTestId("talk-group").last().boundingBox())!, (await page.locator(".agent-talk-form").boundingBox())!];
          expect(last.y + last.height).toBeLessThanOrEqual(bar.y);
          await page.screenshot({ path: info.outputPath(`strip-quiet-390-${colorScheme}-kb${inset}.png`) });
        });

        test(`a word in the head shows the strip, which covers nothing (keyboard ${inset}px)`, async ({ page }, info) => {
          await gotoSynthetic(page, "#/talk/ag-1", "&live=down", "연결 중");
          await expectVisible(page.getByTestId("talk-mine").first());
          await keyboard(page, inset);
          expect(await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue("--bottom-strip").trim())).toBe("44px");
          const strip = (await page.locator(".bottombar").boundingBox())!;
          expect([strip.height, Math.round(strip.y + strip.height)]).toEqual([44, page.viewportSize()!.height - inset]);
          expect(await onTop(page, "[data-testid=freshness-line]")).toBe(true);
          await assertFieldGap(page, strip.y);
          await page.screenshot({ path: info.outputPath(`strip-shown-390-${colorScheme}-kb${inset}.png`) });
        });
      }

      test("a list screen ends above the strip whether it shows or not", async ({ page }) => {
        for (const query of ["", "&live=down"]) {
          await gotoSynthetic(page, "#/todos", `&todos=many${query}`, query ? "연결 중" : "");
          await expect(page.getByTestId("screen-title")).toHaveText("내 할 일");
          await expect(page.getByTestId("nav-todos")).toHaveAttribute("aria-current", "page");
          await expect(page.getByTestId("back")).toHaveCount(0);
          await page.locator(".phone-main").evaluate((m) => (m.scrollTop = m.scrollHeight));
          const [row, top] = [(await page.locator(".phone-main .list > *").last().boundingBox())!, await stripTop(page)];
          const bar = (await page.getByTestId("tab-bar").boundingBox())!;
          expect(bar.y + bar.height).toBeLessThanOrEqual(top);
          expect(row.y + row.height <= bar.y && bar.y - (row.y + row.height) <= 40, query || "quiet").toBe(true);
        }
      });

      test("a detail page leaves the strip showing, and its last line ends above it", async ({ page }) => {
        await gotoSynthetic(page, "#/goals/G2", "&live=down", "연결 중");
        const body = page.locator(".phone-main[data-frame=page]");
        await expectVisible(body);
        await body.evaluate((el) => (el.scrollTop = el.scrollHeight));
        const strip = (await page.locator(".bottombar").boundingBox())!;
        expect(await onTop(page, "[data-testid=freshness-line]")).toBe(true);
        const last = body.locator("article.detail > :not([hidden])").last();
        await expect.poll(async () => { const b = (await last.boundingBox())!; return b.y + b.height; }).toBeLessThanOrEqual(strip.y);
      });

      test("phone timestamps and replies are 13 px", async ({ page }) => {
        await gotoSynthetic(page, "#/talk/ag-1", "", null);
        await expectVisible(page.getByTestId("talk-time").first());
        const sizes = await page.locator(".talk-time, .talk-reply-button").evaluateAll((nodes) => nodes.map((n) => parseFloat(getComputedStyle(n).fontSize)));
        expect(sizes.length > 0 && sizes.every((s) => s === 13)).toBe(true);
      });
    });
  }
});

test("on a phone the bottom bar never covers the last row of #/todos brought into view", async ({ page }) => {
  test.skip(!phoneViewport(page), "phone layout only");
  await page.setViewportSize({ width: 390, height: 480 });
  await gotoSynthetic(page, "#/todos", "&todos=many");
  await expect(page.getByTestId("screen-todos")).toBeVisible();
  const last = page.locator(".phone-main [data-testid=todo-row], .phone-main [data-testid=goal-row]").last();
  for (const bring of [() => last.evaluate((r) => r.scrollIntoView({ block: "end" })), () => page.locator(".phone-main").evaluate((m) => (m.scrollTop = m.scrollHeight))]) {
    await bring();
    const [row, bar] = [(await last.boundingBox())!, await stripTop(page)];
    expect(row.y + row.height, `the last row ends at ${row.y + row.height}, the strip starts at ${bar}`).toBeLessThanOrEqual(bar);
  }
});

for (const [width, hash, details] of [[320, "#/todos", 0], [1152, "#/todos?detail=T3", 1]] as const) {
  test(`at ${width} px with ${details} detail open the to-do form keeps its date and its button on one line, at its right end`, async ({ page }) => {
    await page.setViewportSize({ width, height: 720 });
    await gotoSynthetic(page, hash);
    const form = page.getByTestId("todo-quick-add").locator("form");
    await expectVisible(form);
    await expectCounts([[page.getByTestId("detail-frame"), details]]);
    const [edge, date, add] = await form.evaluate((el) => [el, el.querySelector("input[type=date]")!, el.querySelector("button")!].map((each) => {
      const { right, top, height } = each.getBoundingClientRect();
      return { right, middle: top + height / 2 };
    }));
    expect({ level: Math.abs(date.middle - add.middle) < 1, fromEnd: Math.round(edge.right - add.right) }).toEqual({ level: true, fromEnd: 8 });
  });
}

test("on a 900 px window a goal's tabs run the whole width of its panel", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 844 });
  await gotoSynthetic(page, "#/talk/ag-1/items/G9", "&cards=demo");
  const sheet = page.getByTestId("side-panel");
  await expect(sheet).toHaveAttribute("data-form", "aside");
  const tabs = (await sheet.getByRole("tablist").boundingBox())!;
  expect([tabs.x, tabs.width]).toEqual(await sheet.evaluate(el => [el.getBoundingClientRect().x + el.clientLeft, el.clientWidth]));
});

for (const colorScheme of ["light", "dark"] as const) {
  test(`on a phone a detail page fills the space below its navbar (${colorScheme})`, async ({ page }) => {
    test.skip(!phoneViewport(page), "phone layout only");
    await page.emulateMedia({ colorScheme });
    await gotoSynthetic(page, "#/goals/G2");
    const frame = page.getByTestId("detail-frame");
    await expect(frame).toHaveAttribute("data-frame", "page");
    await settledAnimations(frame);
    const bar = (await page.locator(".navbar").boundingBox())!;
    expect(await frame.boundingBox()).toEqual({ x: 0, y: bar.height, width: bar.width, height: page.viewportSize()!.height - bar.height });
    await expect(page.locator(".detail-scrim, .detail-sheet-grabber, [role=dialog], .phone-main .todos")).toHaveCount(0);
    expect(await frame.evaluate((el) => getComputedStyle(el).backgroundColor)).not.toMatch(/transparent|rgba\(.*, 0\)$/);
  });
}

for (const { name, hash, prepare } of [
  { name: "decision", hash: "#/items/T2" },
  { name: "task with its own name", hash: "#/items/k-102", prepare: (p: Page) => p.locator("[data-frame] .detail-title").evaluate((el, t) => { el.textContent = t; }, "결제: 실패 화면에서 다시 시도 단추와 안내 문구를 휴대폰 폭에 맞게 다시 배치하고 확인하기") },
  { name: "stopped task", hash: "#/items/k-103" },
  { name: "to-do with a due date", hash: "#/items/T3" },
  { name: "goal", hash: "#/goals/G2" },
]) {
  test(`nothing in the ${name} detail frame is cut`, async ({ page }) => {
    await gotoSynthetic(page, hash);
    const frame = page.locator("[data-frame]");
    await expectVisible(frame.locator("article.detail"));
    await expectCounts([[frame.getByTestId("detail-loading"), 0]]);
    if (prepare) await prepare(page);
    expect(await findClippedText(frame)).toEqual([]);
  });
}
