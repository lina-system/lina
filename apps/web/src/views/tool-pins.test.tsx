import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import { SyntheticSource } from "../data/synthetic-source";
import { VIEW_EXAMPLES } from "../data/synthetic-views";
import { openApp } from "../test/helpers";

const QUEUE = "view_7c2e91a04b6d", PIN = { name: "Review queue 핀 고정", exact: true };
afterEach(async () => { await act(async () => cleanup()); localStorage.clear(); });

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
  const [, folder] = source.viewCore.list().filter((view) => view.title === "전시 일정표").map((view) => view.repo);
  expect(folder).toBeTruthy();
  expect(rows[1].textContent).toContain(folder);
  fireEvent.click(rows[1]);
  await waitFor(() => expect(window.location.hash).toBe("#/views/view_00000000000b"));
  window.history.back();
  await waitFor(() => expect((app.getByRole("textbox", { name: "검색" }) as HTMLInputElement).value).toBe("일정"));
});
