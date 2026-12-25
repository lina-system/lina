import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { createElement } from "preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "../../client/src/data/store";
import { navigate } from "./router";
import { THREAD_WORD as T, SEP, W } from "../../client/src/words";
import { openApp, setWide } from "./test/helpers";

afterEach(async () => { await act(async () => cleanup()); vi.unstubAllGlobals(); });

const TITLE = "릴리스 노트 정리", ADDRESS = "#/talk?goal=G1&page=related";
const links = (page: HTMLElement) => within(page).getAllByRole("link").map((link) => link.getAttribute("href"));

test("a phone opens a goal's connection view on its own address, and Back returns to the same list", async () => {
  const view = await openApp("#/talk?agent=ag-1", { wide: false });
  const list = view.getByTestId("goal-list"), main = view.container.querySelector(".phone-main")!;
  main.scrollTop = 40;
  await act(async () => { fireEvent.click(within(list).getByRole("button", { name: `${TITLE}${SEP}${T.solo}` })); });
  expect(window.location.hash).toBe(ADDRESS);
  const page = await view.findByTestId("goal-related");
  expect(within(page).getByText(TITLE, { selector: "b" })).toBeTruthy();
  expect(view.queryByTestId("goal-solo")).toBeNull();
  await act(async () => { fireEvent.click(within(page).getByTestId("page-back")); });
  await waitFor(() => expect(view.queryByTestId("goal-related")).toBeNull());
  expect(window.location.hash).toBe("#/talk?agent=ag-1");
  expect(view.getByTestId("goal-list")).toBe(list);
  expect(within(list).getByRole("button", { name: `Pesk ${T.clear}` }).getAttribute("aria-pressed")).toBe("true");
  expect(main.scrollTop).toBe(40);
});

test("the address alone shows the connection view: a page whose rows open what they name on a phone, the card on a wide window", async () => {
  const phone = await openApp(ADDRESS, { wide: false }), page = await phone.findByTestId("goal-related");
  await waitFor(() => expect(links(page).length).toBeGreaterThan(1));
  for (const link of links(page)) expect(link).toMatch(/^#\/(?:goals|items|runs|reports)\/./);
  await act(async () => { fireEvent.click(within(page).getByRole("link", { name: T.results })); });
  await waitFor(() => expect(window.location.hash).toBe("#/goals/G1"));
  await act(async () => cleanup());

  const again = await openApp(ADDRESS, { wide: false });
  await act(async () => { fireEvent.click(within(await again.findByTestId("goal-related")).getByTestId("page-back")); });
  await waitFor(() => expect(window.location.hash).toBe("#/talk"));
  expect(again.queryByTestId("goal-related")).toBeNull();
  await act(async () => cleanup());

  const wide = await openApp(ADDRESS);
  expect(within(await wide.findByTestId("goal-solo")).getByText(TITLE, { selector: "b > span" })).toBeTruthy();
  expect(wide.queryByTestId("goal-related")).toBeNull();
  await act(async () => { fireEvent.click(within(wide.getByTestId("goal-solo")).getByRole("button", { name: T.unsolo })); });
  await waitFor(() => expect(wide.queryByTestId("goal-solo")).toBeNull());
});

async function chosenInAWideWindow() {
  const view = await openApp("#/talk"), listeners = new Set<() => void>();
  await act(async () => cleanup());
  let wide = true;
  vi.stubGlobal("matchMedia", (media: string) => ({ get matches() { return wide; }, media, addEventListener: (_: string, run: () => void) => listeners.add(run), removeEventListener: (_: string, run: () => void) => listeners.delete(run) }));
  render(createElement(App, { store: view.store }));
  const resize = (to: boolean) => act(async () => { wide = to; for (const run of [...listeners]) run(); });
  await act(async () => { fireEvent.click(await screen.findByRole("button", { name: `${TITLE}${SEP}${T.solo}` })); });
  await screen.findByTestId("goal-solo");
  return resize;
}

test("a goal chosen with its button in a wide window stays in view when the window narrows", async () => {
  const resize = await chosenInAWideWindow();
  await resize(false);
  expect(within(await screen.findByTestId("goal-related")).getByText(TITLE, { selector: "b" })).toBeTruthy();
  expect(window.location.hash).toBe(ADDRESS);
  await resize(true);
  expect(within(await screen.findByTestId("goal-solo")).getByText(TITLE, { selector: "b > span" })).toBeTruthy();
});

test("a search that is open when the window narrows stays open over a chosen goal", async () => {
  const resize = await chosenInAWideWindow(), search = "#/talk?page=search&q=x";
  await act(async () => { navigate(search); });
  await screen.findByTestId("search-palette");
  await resize(false);
  expect(screen.queryByTestId("search-palette")).not.toBeNull();
  expect(window.location.hash).toBe(search);
});

test("the connection page says when its goal does not exist, and offers a retry when the goals cannot be read", async () => {
  const missing = await openApp("#/talk?goal=NOPE&page=related", { wide: false });
  expect(within(await missing.findByTestId("goal-related")).getByText(W.notFound)).toBeTruthy();
  await act(async () => cleanup());
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source);
  let down = true;
  source.read = (async (name, id) => name === "items" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  setWide(false);
  window.history.replaceState(null, "", `/app/${ADDRESS}`);
  render(createElement(App, { store: new Store(source) }));
  const page = within(await screen.findByTestId("goal-related"));
  const retry = await page.findByRole("button", { name: W.retry });
  expect(page.getByRole("status").textContent).toContain(W.readFailed());
  down = false;
  await act(async () => { fireEvent.click(retry); });
  await page.findByText(TITLE, { selector: "b" });
});

test("a file row of the connection page opens the file it names", async () => {
  const view = await openApp("#/talk?goal=G3&page=related", { wide: false }), page = await view.findByTestId("goal-related");
  const isFile = (link: HTMLElement) => /^#\/(?:runs|reports)\//.test(link.getAttribute("href") ?? "");
  await waitFor(() => expect(within(page).getAllByRole("link").some(isFile)).toBe(true));
  const file = within(page).getAllByRole("link").find(isFile)!, address = file.getAttribute("href")!;
  await act(async () => { fireEvent.click(file); });
  await waitFor(() => expect(window.location.hash).toBe(address));
  expect(view.queryByTestId("goal-related")).toBeNull();
});
