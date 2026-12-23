import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../app";
import { SyntheticSource } from "../data/synthetic-source";
import { VIEW_EXAMPLES } from "../data/synthetic-views";
import { navigate } from "../router";
import { openApp, settle } from "../test/helpers";
import { W } from "../../../client/src/words";

const QUEUE = "view_7c2e91a04b6d", PIN = { name: "Review queue 핀 고정", exact: true };
afterEach(async () => { await act(async () => cleanup()); localStorage.clear(); vi.restoreAllMocks(); });

test("a pinned tool opens from the rail after a restart, and unpinning only takes the shortcut away", async () => {
  const app = await openApp("#/desk", { source: new SyntheticSource() });
  expect(app.queryByTestId("pinned-tools")).toBeNull();
  fireEvent.click(await app.findByRole("button", PIN));
  await app.findByTestId("pinned-tools");
  await act(async () => cleanup());
  const again = await openApp("#/talk", { source: new SyntheticSource() });
  fireEvent.click(await again.findByTestId("pinned-tools"));
  fireEvent.click(within(again.getByRole("menu", { name: "핀 고정" })).getByRole("menuitem", { name: "Review queue" }));
  await waitFor(() => expect(window.location.hash).toBe(`#/views/${QUEUE}`));
  await again.findByRole("heading", { name: "Review queue" });
  fireEvent.click(within(await again.findByTestId("desk-views")).getByRole("button", PIN));
  await waitFor(() => expect(again.queryByTestId("pinned-tools")).toBeNull());
  expect(within(again.getByTestId("desk-views")).getByText("Review queue")).toBeTruthy();
});

test("a phone lists the pinned tools on the person's page, only while there are any", async () => {
  const empty = await openApp("#/me", { source: new SyntheticSource(), wide: false });
  await empty.findByTestId("screen-me");
  expect(empty.queryByTestId("me-tools")).toBeNull();
  await act(async () => cleanup());
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([QUEUE]));
  const app = await openApp("#/me", { source: new SyntheticSource(), wide: false });
  expect(within(await app.findByTestId("me-tools")).getByRole("link", { name: "Review queue" }).getAttribute("href")).toBe(`#/views/${QUEUE}`);
});

test("a tool that is gone leaves no name behind, and a new one of the same name is not pinned", async () => {
  const source = new SyntheticSource(), list = source.viewCore.list.bind(source.viewCore);
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([QUEUE]));
  const app = await openApp("#/talk", { source });
  await app.findByTestId("pinned-tools");
  source.viewCore.list = () => list().filter((view) => view.id !== QUEUE);
  source.viewCore.put({ ...VIEW_EXAMPLES.queue, id: "view_00000000000b" });
  await act(async () => app.store.refreshViews(true));
  await waitFor(() => expect(app.queryByTestId("pinned-tools")).toBeNull());
  expect(localStorage.getItem("lina-app:tool-pins")).not.toContain("Review");
});

test("search finds a tool by part of its name, says what it belongs to, and Back restores the search", async () => {
  const source = new SyntheticSource();
  source.viewCore.put({ ...VIEW_EXAMPLES.queue, id: "view_00000000000a", title: "전시 일정표", goal: "G1" });
  source.viewCore.put({ ...VIEW_EXAMPLES.queue, id: "view_00000000000b", title: "전시 일정표", goal: null });
  const app = await openApp("#/talk", { source });
  fireEvent.click(app.getByTestId("chat-search"));
  fireEvent.input(app.getByRole("textbox", { name: "검색" }), { target: { value: "일정" } });
  const rows = await waitFor(() => {
    const found = app.getAllByTestId("search-row").filter((row) => row.dataset.kind === "tool");
    expect(found).toHaveLength(2);
    return found;
  });
  expect(rows[0].textContent).toContain("릴리스 노트 정리");
  expect(rows[1].textContent).not.toContain("릴리스 노트 정리");
  expect(rows[1].textContent).toContain(W.deskInbox);
  fireEvent.click(rows[1]);
  await waitFor(() => expect(window.location.hash).toBe("#/views/view_00000000000b"));
  window.history.back();
  await waitFor(() => expect((app.getByRole("textbox", { name: "검색" }) as HTMLInputElement).value).toBe("일정"));
});

test("live messages do not read the tool list again and again, and the rail and the Desk share one read", async () => {
  const source = new SyntheticSource(), read = vi.spyOn(source, "views");
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([QUEUE]));
  const app = await openApp("#/desk", { source });
  await app.findByTestId("pinned-tools");
  await app.findByTestId("desk-views");
  // One read when the screens open and one when the live stream does, however many places show tools.
  await waitFor(() => expect(read.mock.calls.length).toBeGreaterThanOrEqual(2));
  await act(async () => settle());
  const opened = 2, now = Date.now(), clock = vi.spyOn(Date, "now");
  expect(read).toHaveBeenCalledTimes(opened);
  for (let i = 0; i < 5; i += 1) await act(async () => app.store.refreshViews(false));
  expect(read).toHaveBeenCalledTimes(opened);
  clock.mockReturnValue(now + 61_000);
  await act(async () => app.store.refreshViews(false));
  expect(read).toHaveBeenCalledTimes(opened + 1);
  await act(async () => app.store.refreshViews(true));
  expect(read).toHaveBeenCalledTimes(opened + 2);
});

test("a tool list that could not be read again keeps the tools, and a refused one leaves no name", async () => {
  const source = new SyntheticSource();
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([QUEUE]));
  const app = await openApp("#/desk", { source });
  await app.findByTestId("pinned-tools");
  const read = vi.spyOn(source, "views").mockResolvedValue({ ok: false, status: 0 });
  await act(async () => { app.store.refreshViews(true); await settle(); });
  expect(read).toHaveBeenCalled();
  expect([app.queryByTestId("pinned-tools"), app.queryByTestId("desk-views")]).not.toContain(null);
  read.mockResolvedValue({ ok: false, status: 403 });
  await act(async () => { app.store.refreshViews(true); await settle(); });
  expect([app.queryByTestId("pinned-tools"), app.queryByTestId("desk-views")]).toEqual([null, null]);
});

test("search says that the tools could not be read instead of finding nothing", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "views").mockResolvedValue({ ok: false, status: 0 });
  const answers: Promise<unknown>[] = [], work = source.searchWork.bind(source), talk = source.searchTalk.bind(source);
  source.searchWork = (...args) => { const answer = work(...args); answers.push(answer); return answer; };
  source.searchTalk = (...args) => { const answer = talk(...args); answers.push(answer); return answer; };
  const app = await openApp("#/talk", { source });
  fireEvent.click(app.getByTestId("chat-search"));
  fireEvent.input(app.getByRole("textbox", { name: "검색" }), { target: { value: "Review queue" } });
  expect((await app.findByTestId("tool-search-failed")).textContent).toBe(W.readFailed("도구"));
  await waitFor(() => expect(answers).toHaveLength(2));
  await act(async () => { await Promise.all(answers); });
  expect(app.queryByTestId("search-none")).toBeNull();
});

test("the open menu keeps the focus when the tool in hand goes away", async () => {
  const source = new SyntheticSource(), list = source.viewCore.list.bind(source.viewCore), ids = list().map((view) => view.id);
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([...ids, ids[0]]));
  const app = await openApp("#/talk", { source });
  fireEvent.click(await app.findByTestId("pinned-tools"));
  const items = () => app.getAllByRole("menuitem");
  expect(items()).toHaveLength(ids.length);
  expect(document.activeElement).toBe(items()[0]);
  source.viewCore.list = () => list().filter((view) => view.id !== ids[0]);
  await act(async () => app.store.refreshViews(true));
  await waitFor(() => expect(items()).toHaveLength(ids.length - 1));
  expect(document.activeElement).toBe(items()[0]);
});

test("search does not claim to find nothing when only an older tool list is at hand", async () => {
  const source = new SyntheticSource();
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([QUEUE]));
  const app = await openApp("#/talk", { source });
  await app.findByTestId("pinned-tools");
  vi.spyOn(source, "views").mockResolvedValue({ ok: false, status: 0 });
  await act(async () => { app.store.refreshViews(true); await settle(); });
  const answers: Promise<unknown>[] = [], work = source.searchWork.bind(source), talk = source.searchTalk.bind(source);
  source.searchWork = (...args) => { const answer = work(...args); answers.push(answer); return answer; };
  source.searchTalk = (...args) => { const answer = talk(...args); answers.push(answer); return answer; };
  fireEvent.click(app.getByTestId("chat-search"));
  fireEvent.input(app.getByRole("textbox", { name: "검색" }), { target: { value: "qqzzxx" } });
  await waitFor(() => expect(answers).toHaveLength(2));
  await act(async () => { await Promise.all(answers); await settle(); });
  expect(app.queryByTestId("search-none")).toBeNull();
  expect(app.getByTestId("tool-search-failed").textContent).toBe(W.readFailed("도구"));
});

test("the open menu keeps the focus when another tool takes the place of the one in hand", async () => {
  const source = new SyntheticSource(), list = source.viewCore.list.bind(source.viewCore), [first, second] = list(), next = "view_00000000000b";
  localStorage.setItem("lina-app:tool-pins", JSON.stringify([first.id, second.id, next]));
  const app = await openApp("#/talk", { source });
  fireEvent.click(await app.findByTestId("pinned-tools"));
  const items = () => app.getAllByRole("menuitem");
  expect(items()).toHaveLength(2);
  app.getByRole("menuitem", { name: second.title }).focus();
  source.viewCore.list = () => [first, { ...second, id: next, title: "전시 일정표" }];
  await act(async () => app.store.refreshViews(true));
  await app.findByRole("menuitem", { name: "전시 일정표" });
  expect(items()).toHaveLength(2);
  expect(document.activeElement).toBe(items()[0]);
});

test("an answer to a list that was closed does not replace the newer one", async () => {
  const source = new SyntheticSource(), asks: ((title: string) => void)[] = [];
  vi.spyOn(source, "views").mockImplementation(() => new Promise((done) => { asks.push((title) => done({ ok: true, views: source.viewCore.list().map((view) => ({ ...view, title })) })); }));
  const app = await openApp("#/desk", { source });
  await waitFor(() => expect(asks).toHaveLength(1));
  await act(async () => { navigate({ name: "talks" }); await settle(); });
  await waitFor(() => expect(app.queryByTestId("screen-desk")).toBeNull());
  await act(async () => { navigate({ name: "desk" }); await settle(); });
  await waitFor(() => expect(asks).toHaveLength(2));
  await act(async () => { asks[1]("Newer"); await settle(); });
  await act(async () => { asks[0]("Older"); await settle(); });
  expect((await app.findByTestId("desk-views")).textContent).toContain("Newer");
  expect(app.getByTestId("desk-views").textContent).not.toContain("Older");
});

test("the tool names go when the app closes, so the next sign-in does not see them", async () => {
  const source = new SyntheticSource();
  const app = await openApp("#/desk", { source });
  await app.findByTestId("desk-views");
  await act(async () => cleanup());
  const read = vi.spyOn(source, "views").mockImplementation(() => new Promise(() => {}));
  const again = render(<App store={app.store} />);
  await again.findByTestId("screen-desk");
  await waitFor(() => expect(read).toHaveBeenCalled());
  expect(again.queryByTestId("desk-views")).toBeNull();
});
