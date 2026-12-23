// lina#25 in the built app on the synthetic core: the two shared #26 examples at 1280 and 390, light and dark, in
// Chromium and WebKit, used by keyboard on the Mac and by touch on the phone. Captures go to captures/view-*.png.
import { mkdirSync } from "node:fs";
import { expect, test, type Page, type TestInfo } from "@playwright/test";
import { deskFilePath, VIEWS_PATH, viewPath } from "../../client/src/api/client";
import { SyntheticViews, VIEW_EXAMPLES } from "../src/data/synthetic-views";
import { gotoSynthetic, LIST_ROUTES, phoneViewport, serveCore, settledAnimations } from "./helpers";

const QUEUE = "#/views/view_7c2e91a04b6d", COMPARE = "#/views/view_3f9a1c20b7de";
const tag = (page: Page, info: TestInfo, dark = false) => `${phoneViewport(page) ? "390" : "1280"}${dark || info.project.name.includes("dark") ? "-dark" : ""}${info.project.name.includes("webkit") ? "-webkit" : ""}`;
const part = (page: Page, id: string) => page.locator(`[data-part="${id}"]`);
const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1);

async function shot(page: Page, name: string, info: TestInfo, dark = false) {
  await settledAnimations(page);
  expect(await fits(page)).toBe(true);
  await page.screenshot({ path: `captures/view-${name}-${tag(page, info, dark)}.png`, fullPage: true, animations: "disabled" });
}

test.beforeAll(() => { mkdirSync("captures", { recursive: true }); });

test("the Desk lists views by name, and both views draw from the shared examples", async ({ page }, info) => {
  await gotoSynthetic(page, "#/desk");
  const list = page.getByTestId("desk-views");
  await expect(list.getByTestId("view-row")).toHaveText(["Review queue", "Mix comparison"]);
  await shot(page, "desk", info);
  await list.getByText("Mix comparison").click();
  await expect(page.getByRole("heading", { name: "Mix comparison" })).toBeVisible();
  await expect(part(page, "listen").getByRole("tab")).toHaveText(["1", "2", "3"]);
  await expect(part(page, "pick").getByRole("button", { name: "2" })).toHaveAttribute("aria-pressed", "true");
  await expect(page.locator("body")).not.toContainText("mix-b");
  await expect(part(page, "all_notes").getByRole("cell", { name: "2", exact: true })).toHaveCSS("text-align", "right");
  await expect(part(page, "all_notes").getByRole("cell", { name: "the vocal sits better" })).toHaveCSS("text-align", "left");
  await shot(page, "compare", info);
  await gotoSynthetic(page, QUEUE);
  await expect(part(page, "queue")).toHaveAttribute("data-state", "empty");
  await shot(page, "queue", info);
  if (!info.project.name.includes("dark")) {
    await page.emulateMedia({ colorScheme: "dark" });
    await shot(page, "queue", info, true);
    await gotoSynthetic(page, COMPARE);
    await expect(part(page, "pick").getByRole("button", { name: "2" })).toHaveAttribute("aria-pressed", "true");
    await shot(page, "compare", info, true);
  }
});

test("by keyboard: add to the queue with Enter, move the pick with Enter, and write a memo", async ({ page }, info) => {
  test.skip(phoneViewport(page), "the phone is used by touch");
  await gotoSynthetic(page, QUEUE);
  const what = part(page, "new_item").getByLabel("What to review");
  await what.focus();
  await page.keyboard.type("Contract draft");
  await page.keyboard.press("Enter");
  await expect(part(page, "queue").getByRole("cell", { name: "Contract draft" })).toBeVisible();
  await expect(what).toHaveValue("");
  await gotoSynthetic(page, COMPARE);
  const one = part(page, "pick").getByRole("button", { name: "1" });
  await one.focus();
  await page.keyboard.press("Enter");
  await expect(one).toHaveAttribute("aria-pressed", "true");
  // WebKit moves focus to buttons with Option-Tab, as Safari does by default.
  await page.keyboard.press(info.project.name.includes("webkit") ? "Alt+Tab" : "Tab");
  await expect(part(page, "pick").getByRole("button", { name: "2" })).toBeFocused();
  await part(page, "memo").getByLabel("Comment").focus();
  await page.keyboard.type("too bright");
  await page.keyboard.press("Enter");
  await expect(part(page, "all_notes").getByRole("cell", { name: "too bright" })).toBeVisible();
  await shot(page, "compare-kept", info);
});

test("by touch on the phone: every control is a full touch target, and a tap moves the pick", async ({ page }, info) => {
  test.skip(!phoneViewport(page), "touch targets are a phone rule");
  await gotoSynthetic(page, COMPARE);
  const chips = part(page, "pick").getByRole("button");
  await expect(chips).toHaveCount(3);
  await settledAnimations(page.getByTestId("detail-frame"));
  for (const box of await Promise.all((await chips.all()).map((c) => c.boundingBox()))) expect(box!.height).toBeGreaterThanOrEqual(44);
  await chips.nth(0).tap();
  await expect(chips.nth(0)).toHaveAttribute("aria-pressed", "true");
  await part(page, "listen").getByRole("tab", { name: "1" }).tap();
  const add = part(page, "memo").getByRole("button");
  expect((await add.boundingBox())!.height).toBeGreaterThanOrEqual(44);
  await shot(page, "compare-touch", info);
});

/** Two seconds of 8 kHz mono sound, silent in its second half. */
function wav(): Buffer {
  const rate = 8000, samples = rate * 2, file = Buffer.alloc(44 + samples, 128);
  file.write("RIFF", 0); file.writeUInt32LE(36 + samples, 4); file.write("WAVEfmt ", 8); file.writeUInt32LE(16, 16); file.writeUInt16LE(1, 20); file.writeUInt16LE(1, 22);
  file.writeUInt32LE(rate, 24); file.writeUInt32LE(rate, 28); file.writeUInt16LE(1, 32); file.writeUInt16LE(8, 34); file.write("data", 36); file.writeUInt32LE(samples, 40);
  for (let i = 0; i < rate; i += 1) file[44 + i] = 128 + Math.round(100 * Math.sin((2 * Math.PI * 220 * i) / rate));
  return file;
}

async function serveView(page: Page, core: SyntheticViews, id: string): Promise<void> {
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["desk"]],
    onApi: async (route, url) => {
      if (`${url.pathname}${url.search}` !== viewPath(id)) return false;
      const read = await core.open(id);
      if (read.ok) await route.fulfill({ json: read.view });
      return read.ok;
    },
  });
}

test.describe("a comparison over HTTP", () => {
  test.use({ serviceWorkers: "block" });
  test("a form offers the tool's files by name, each a full touch target with a long name inside it", async ({ page }, info) => {
    const { mixes, notes } = VIEW_EXAMPLES.compare.sources, long = "가을발매앨범타이틀곡최종마스터링전믹스검토용파일".repeat(6);
    if (mixes.kind !== "files" || notes.kind !== "records") throw new Error("the shared example compares files and keeps notes");
    const def = { ...VIEW_EXAMPLES.compare,
      sources: { ...VIEW_EXAMPLES.compare.sources, mixes: { ...mixes, files: mixes.files.map((f, i) => (i ? f : { ...f, path: `${long}.wav` })) }, notes: { ...notes, fields: { ...notes.fields, against: { type: "items" as const, of: "mixes" } } } },
      layout: [...VIEW_EXAMPLES.compare.layout.map((p) => (p.id === "listen" ? { ...p, labels: "shown" as const } : p)), { id: "new_note", kind: "input" as const, source: "notes", fields: [{ key: "item", label: "Mix" }, { key: "against", label: "Against" }] }] };
    await serveView(page, new SyntheticViews().put(def), def.id);
    await page.goto(`/app/${COMPARE}`);
    const form = part(page, "new_note"), rows = form.getByRole("group", { name: "Against" }).locator("label");
    await expect(rows).toHaveText([long, "mix-b", "mix-c"]);
    await form.getByRole("combobox", { name: "Mix" }).selectOption({ label: "mix-b" });
    await form.getByRole("checkbox", { name: "mix-c" }).check();
    await settledAnimations(page);
    const frame = (await form.locator("form").boundingBox())!;
    for (const box of await Promise.all((await rows.all()).map((r) => r.boundingBox()))) {
      expect(box!.height).toBeGreaterThanOrEqual(44);
      expect(box!.x + box!.width).toBeLessThanOrEqual(frame.x + frame.width);
    }
    await shot(page, "file-fields", info);
  });
  test("a file name longer than the pane, without a space, wraps inside its choice", async ({ page }) => {
    const { mixes } = VIEW_EXAMPLES.compare.sources, long = "가을발매앨범타이틀곡최종마스터링전믹스검토용파일".repeat(6);
    if (mixes.kind !== "files") throw new Error("the shared example compares files");
    const named = { ...VIEW_EXAMPLES.compare, sources: { ...VIEW_EXAMPLES.compare.sources, mixes: { ...mixes, files: mixes.files.map((f, i) => ({ ...f, path: `${long}${i + 1}.wav` })) } }, layout: VIEW_EXAMPLES.compare.layout.map((p) => (p.id === "listen" ? { ...p, labels: "shown" as const } : p)) };
    await serveView(page, new SyntheticViews().put(named), named.id);
    await page.goto(`/app/${COMPARE}`);
    const chips = part(page, "pick").getByRole("button");
    await expect(chips).toHaveText([1, 2, 3].map((n) => `${long}${n}`));
    const spill = await chips.evaluateAll((all) => all.map((chip) => {
      const text = document.createRange();
      text.selectNodeContents(chip);
      const inner = text.getBoundingClientRect(), outer = chip.getBoundingClientRect();
      return Math.max(outer.left - inner.left, inner.right - outer.right, outer.top - inner.top, inner.bottom - outer.bottom);
    }));
    expect(Math.max(...spill)).toBeLessThanOrEqual(0);
    // Text over a rounded corner still hits the chip, so each line's ends are measured against the corner's curve.
    const past = await chips.evaluateAll((all) => all.flatMap((chip) => {
      const text = document.createRange(), box = chip.getBoundingClientRect(), radius = Math.min(parseFloat(getComputedStyle(chip).borderTopLeftRadius), box.height / 2, box.width / 2);
      text.selectNodeContents(chip);
      return [...text.getClientRects()].flatMap((line) => [line.left - box.left, box.right - line.right].flatMap((x) => [line.top - box.top, box.bottom - line.bottom].map((y) => (x < radius && y < radius ? Math.hypot(radius - x, radius - y) - radius : 0))));
    }));
    expect(Math.max(...past)).toBeLessThanOrEqual(0);
  });

  test("beside a goal in a narrow window the title stays readable and sharing stays inside the pane", async ({ page }, info) => {
    test.skip(phoneViewport(page), "a phone shows one pane at a time");
    const queue = { ...VIEW_EXAMPLES.queue, goal: "G1" }, core = new SyntheticViews().put(queue);
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["desk"], ["item", "G1"]],
      onApi: async (route, url) => {
        if (url.pathname === VIEWS_PATH) { await route.fulfill({ json: { views: core.list() } }); return true; }
        if (`${url.pathname}${url.search}` !== viewPath(queue.id)) return false;
        const read = await core.open(queue.id);
        if (read.ok) await route.fulfill({ json: read.view });
        return read.ok;
      },
    });
    await page.goto("/app/#/threads/ag-1/G1");
    await page.getByTestId("thread-detail").click();
    await page.getByRole("tab", { name: "결과물", exact: true }).click();
    await page.getByTestId("goal-views").getByText(queue.title).click();
    const sharing = page.getByTestId("view-sharing");
    await sharing.locator("summary").click();
    await expect(sharing.getByTestId("share-file").first()).toBeVisible();
    await expect(page.getByTestId("goal-list")).toBeVisible();
    for (const width of [900, 1024, 1280]) {
      await page.setViewportSize({ width, height: 800 });
      await shot(page, `share-beside-goal-${width}`, info);
      const pane = (await page.getByTestId("detail-pane").boundingBox())!, title = (await page.getByRole("heading", { name: queue.title }).boundingBox())!;
      expect.soft(title.height, `title lines at ${width}`).toBeLessThan(30);
      for (const control of await sharing.locator("select, input, button").all()) {
        const box = (await control.boundingBox())!;
        expect.soft(box.x, `left edge at ${width}`).toBeGreaterThanOrEqual(pane.x);
        expect.soft(box.x + box.width, `right edge at ${width}`).toBeLessThanOrEqual(pane.x + pane.width);
      }
    }
  });
  test("beside a goal in a short window every sharing control can be reached under a long title", async ({ page }) => {
    test.skip(phoneViewport(page), "a phone shows one pane at a time");
    const queue = { ...VIEW_EXAMPLES.compare, goal: "G1", title: "가을 발매 앨범 타이틀곡 최종 마스터링 전 믹스 검토 목록" }, core = new SyntheticViews().put(queue);
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["desk"], ["item", "G1"]],
      onApi: async (route, url) => {
        if (url.pathname === VIEWS_PATH) { await route.fulfill({ json: { views: core.list() } }); return true; }
        if (`${url.pathname}${url.search}` !== viewPath(queue.id)) return false;
        const read = await core.open(queue.id);
        if (read.ok) await route.fulfill({ json: read.view });
        return read.ok;
      },
    });
    await page.goto("/app/#/threads/ag-1/G1");
    await page.getByTestId("thread-detail").click();
    await page.getByRole("tab", { name: "결과물", exact: true }).click();
    await page.getByTestId("goal-views").getByText(queue.title).click();
    const sharing = page.getByTestId("view-sharing");
    await sharing.locator("summary").click();
    await expect(sharing.getByTestId("share-file").first()).toBeVisible();
    await expect(page.getByTestId("goal-list")).toBeVisible();
    for (const [width, height] of [[900, 650], [900, 600], [1024, 600], [1280, 650]]) {
      await page.setViewportSize({ width, height });
      const reached = await sharing.evaluate((details) => {
        const panel = details.querySelector(".view-share-panel")!, never = new Set(details.querySelectorAll("summary, select, input, button"));
        let pane = details.parentElement!;
        while (!/auto|scroll/.test(getComputedStyle(pane).overflowY)) pane = pane.parentElement!;
        for (const paneAt of [0, 0.5, 1]) for (const panelAt of [0, 0.25, 0.5, 0.75, 1]) {
          pane.scrollTop = paneAt * (pane.scrollHeight - pane.clientHeight);
          panel.scrollTop = panelAt * (panel.scrollHeight - panel.clientHeight);
          for (const control of never) {
            const box = control.getBoundingClientRect(), hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
            if (hit && control.contains(hit)) never.delete(control);
          }
        }
        return [...never].map((control) => control.textContent || control.tagName);
      });
      expect.soft(reached, `out of reach at ${width}x${height}`).toEqual([]);
    }
  });


  test("a take plays from its file: its length, its place and its waveform come from the decoded sound", async ({ page }) => {
    const shown = { ...VIEW_EXAMPLES.compare, layout: VIEW_EXAMPLES.compare.layout.map((p) => (p.id === "listen" ? { ...p, labels: "shown" as const } : p)) };
    const core = new SyntheticViews().put(shown), files = new Set(shown.sources.mixes.kind === "files" ? shown.sources.mixes.files.map((f) => deskFilePath(f.repo, f.path)) : []);
    await serveCore(page, {
      routes: [...LIST_ROUTES, ["desk"]],
      onApi: async (route, url) => {
        if (`${url.pathname}${url.search}` === viewPath(shown.id)) { const read = await core.open(shown.id); if (read.ok) await route.fulfill({ json: read.view }); return read.ok; }
        if (!files.has(`${url.pathname}${url.search}`)) return false;
        await route.fulfill({ contentType: "audio/wav", body: wav() });
        return true;
      },
    });
    await page.goto(`/app/${COMPARE}`);
    const listen = part(page, "listen"), row = listen.getByRole("listitem").nth(1);
    await row.getByRole("button").click();
    await expect(row).toContainText("0:02");
    await expect(page.getByTestId("view-player-left")).toHaveText("-0:02");
    const loudness = await listen.locator("canvas").evaluate((canvas: HTMLCanvasElement) => {
      const { width, height } = canvas, painted = (from: number) => canvas.getContext("2d")!.getImageData(from, 0, width / 2, height).data.filter((_, i) => i % 4 === 3).filter((a) => a > 0).length;
      return { sound: painted(0), silence: painted(Math.floor(width / 2)) };
    });
    expect(loudness.sound).toBeGreaterThan(loudness.silence * 4);
    await listen.getByRole("slider").press("End");
    await expect(page.getByTestId("view-player-at")).toHaveText("0:02");
    expect(await fits(page)).toBe(true);
  });
});
