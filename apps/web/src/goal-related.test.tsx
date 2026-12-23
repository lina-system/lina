import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { THREAD_WORD as T, SEP } from "../../client/src/words";
import { openApp } from "./test/helpers";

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
  expect(within(await wide.findByTestId("goal-solo")).getByText(TITLE, { selector: "b" })).toBeTruthy();
  expect(wide.queryByTestId("goal-related")).toBeNull();
  await act(async () => { fireEvent.click(within(wide.getByTestId("goal-solo")).getByRole("button", { name: T.unsolo })); });
  await waitFor(() => expect(wide.queryByTestId("goal-solo")).toBeNull());
});
