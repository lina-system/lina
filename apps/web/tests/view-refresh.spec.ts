import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import { EVENTS_PATH, VIEW_EDIT_PATH, VIEWS_PATH, viewPath, type DeskViewRead } from "../../client/src/api/client";
import { SyntheticViews, VIEW_EXAMPLES } from "../src/data/synthetic-views";
import { LIST_ROUTES, serveCore } from "./helpers";

test.use({ serviceWorkers: "block" });

const queue = { ...VIEW_EXAMPLES.queue, goal: "G2" };
const field = (page: Page) => page.getByLabel("What to review");
const row = (page: Page, name: string) => page.getByRole("cell", { name });

test("a mounted chat tool follows Desk saves, rejects a stale draft and resyncs across a gap", async ({ page, context }, info) => {
  const core = new SyntheticViews().put(queue), desk = await context.newPage();
  const reads: DeskViewRead[] = [], deskReads: DeskViewRead[] = [];
  let delay = false, resume = () => {}, captured = () => {};
  const older = new Promise<void>(resolve => { captured = resolve; });
  const held = new Promise<void>(resolve => { resume = resolve; });
  for (const client of [page, desk]) await serveCore(client, {
    routes: [...LIST_ROUTES, ["desk"], ["item", "G2"]],
    talk: { agent: "ag-1", session_id: "app-ag-1", messages: [
      { id: "view-card", role: "assistant", content: "Review these", timestamp: 1, ref: { kind: "view", id: queue.id, title: queue.title } },
    ] },
    onApi: async (route, url) => {
      if (url.pathname === VIEWS_PATH) await route.fulfill({ json: { views: core.list() } });
      else if (`${url.pathname}${url.search}` === viewPath(queue.id)) {
        const result = await core.open(queue.id);
        if (!result.ok) throw new Error(result.code);
        if (client === page && delay) { delay = false; captured(); await held; }
        (client === page ? reads : deskReads).push(result.view);
        await route.fulfill({ json: result.view });
      } else if (url.pathname === VIEW_EDIT_PATH) {
        const result = await core.edit(route.request().postDataJSON());
        if (result.ok) await route.fulfill({ json: result });
        else await route.fulfill({ status: 409, json: { error: { code: result.code }, current: result.current } });
      } else return false;
      return true;
    },
  });
  let connect = (socket: WebSocketRoute) => { socket.send(JSON.stringify({ cursor: "1", events: [] })); };
  let connected: (socket: WebSocketRoute) => void;
  const first = new Promise<WebSocketRoute>(resolve => { connected = resolve; });
  await page.routeWebSocket(url => url.pathname === EVENTS_PATH, socket => { connect(socket); connected(socket); });
  await page.goto("/app/#/talk/ag-1");
  const socket = await first;
  await page.getByTestId("view-card").click();
  await field(page).fill("Unsent note");
  await desk.goto("/app/#/desk");
  await desk.getByTestId("desk-views").getByText(queue.title).click();
  const save = async (text: string) => {
    await field(desk).fill(text);
    await field(desk).press("Enter");
    await expect(row(desk, text)).toBeVisible();
  };
  await save("First change");
  socket.send(JSON.stringify({ cursor: "1", events: [] }));
  await expect(row(page, "First change")).toBeVisible();
  await expect(field(page)).toHaveValue("Unsent note");
  const revision = reads.at(-1)?.sources.items.version;
  await desk.goto("/app/#/goals/G2");
  await desk.getByRole("tab", { name: "결과물" }).click();
  await desk.getByTestId("goal-views").getByText(queue.title).click();
  await expect(row(desk, "First change")).toBeVisible();
  expect(revision).toBe(deskReads.at(-1)?.sources.items.version);
  expect(revision).toBe(core.data(queue.id, "items")?.version);
  await field(page).press("Enter");
  await expect(page.getByTestId("view-notice")).toHaveText("저장 충돌");
  await expect(field(page)).toHaveValue("Unsent note");
  await expect(row(page, "Unsent note")).toHaveCount(0);

  delay = true;
  socket.send(JSON.stringify({ cursor: "2", resync: true }));
  await older;
  let reconnect = () => {};
  const saved = new Promise<void>(resolve => { reconnect = resolve; });
  connect = next => {
    expect(new URL(next.url()).searchParams.get("since")).toBe("2");
    void saved.then(() => next.send(JSON.stringify({ cursor: "503", resync: true })));
  };
  await socket.close();
  await save("After reconnect");
  core.revoke(queue.id, "items", ["read"]);
  reconnect();
  await expect(row(page, "After reconnect")).toBeVisible();
  await expect(field(page)).toBeDisabled();
  const response = page.waitForResponse(r => r.url().endsWith(viewPath(queue.id)));
  resume();
  await (await response).finished();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(row(page, "After reconnect")).toBeVisible();
  await expect(field(page)).toHaveValue("Unsent note");
  await expect(field(page)).toBeDisabled();
  await page.screenshot({ path: `captures/view-refresh-${info.project.name}.png` });
});

test("text typed in an open tool is hidden while the core refuses the token, back for the same one and gone for another (lina#2825)", async ({ page }, info) => {
  const core = new SyntheticViews().put(queue), words = "Unsent note", edits: string[] = [];
  let taken = "token-a";
  await serveCore(page, {
    routes: [...LIST_ROUTES, ["desk"], ["item", "G2"]],
    onApi: async (route, url) => {
      const token = route.request().headers()["x-lina-token"], edit = url.pathname === VIEW_EDIT_PATH;
      if (edit) edits.push(token);
      if (edit || token !== taken) await route.fulfill({ status: 401, json: { error: { code: "unauthorized", message: "x" } } });
      else if (`${url.pathname}${url.search}` === viewPath(queue.id)) {
        const result = await core.open(queue.id);
        if (!result.ok) throw new Error(result.code);
        await route.fulfill({ json: result.view });
      } else return false;
      return true;
    },
  });
  const token = page.getByTestId("token-entry").locator("input"), enter = async (text: string) => { await token.fill(text); await token.press("Enter"); };
  const refuse = async () => { await field(page).press("Enter"); await expect(token).toBeVisible(); };
  await page.goto(`/app/#/views/${queue.id}`);
  await field(page).fill(words);
  await refuse();
  await expect(field(page)).toHaveCount(0);
  await page.screenshot({ path: info.outputPath("refused.png") });
  await enter("token-a");
  await expect(field(page)).toHaveValue(words);
  await page.screenshot({ path: info.outputPath("returned.png") });
  await refuse();
  taken = "token-b";
  // Someone else starts on a new page, at Home.
  await Promise.all([page.waitForEvent("load"), enter("token-b")]);
  await page.goto(`/app/#/views/${queue.id}`);
  await expect(field(page)).toHaveValue("");
  expect(edits).toEqual(["token-a", "token-a"]);
});
