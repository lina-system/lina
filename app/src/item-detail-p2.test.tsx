import { render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { REPORT_IDS } from "./fixtures/reports";
import { generateScene, MANY_FINISHED } from "./fixtures/synthetic";
import { story } from "./model/story";

// lina-app#305's follow-up: three gaps of an item's detail (why first, then history).

async function open(hash: string, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

test("a follow-up links the task it follows when that task is older than the newest closed rows the lists read", async () => {
  const now = Math.floor(Date.now() / 1000);
  const source = new SyntheticSource({ now, manyFinished: true });
  // k-105 closed before every one of the MANY_FINISHED tasks: outside the first page of the final rows.
  const earlier = source.scene.rows.find((row) => row.id === "k-105")!;
  (earlier as { since: number }).since = now - (MANY_FINISHED + 10) * 3 * 3600;
  const view = await open("#/items/k-106", source);
  const follows = await waitFor(() => view.getByTestId("item-follows"));
  expect(within(follows).getByRole("link").textContent).toBe(earlier.title);
});

test("a task opened at its item address shows the report that belongs to it", async () => {
  const view = await open("#/items/k-101", new SyntheticSource({ delegatedTodos: true, reports: true }));
  const box = await waitFor(() => view.getByTestId("card-reports"));
  await waitFor(() => expect(within(box).getByTestId("report-card").getAttribute("data-report")).toBe(REPORT_IDS.long));
});

test("a done task's history ends with its close and the result the agent wrote", () => {
  const scene = generateScene(undefined, { now: 1_800_000_000 });
  const done = scene.rows.find((row) => row.id === "k-105")!;
  const { history } = story(done, scene.rows);
  expect(history[history.length - 1].text).toContain(done.line);
});
