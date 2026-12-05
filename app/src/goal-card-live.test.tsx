import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { CARD_IDS } from "./fixtures/synthetic";

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

/** The goal session writes the goal's line: the record changes and the core sends its `work` event. */
class GoalSession extends SyntheticSource {
  writeLine(id: string, line: string): void {
    this.scene.rows.find((row) => row.id === id)!.line = line;
    this.changed({ source: "work", kind: "goal", id });
  }
}

// lina-app#416
test("a goal card in the chat shows the goal's new line once its event comes, with no reload", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const source = new GoalSession({ cards: true, now: Math.floor(Date.now() / 1000) });
  const id = CARD_IDS.goals[0];
  const goal = source.scene.rows.find((row) => row.id === id)!;
  const store = new Store(source);
  const view = render(<App store={store} />);
  const card = () => view.container.querySelector(`[data-testid=item-card][data-item="${id}"] .item-card-status .one-line`)?.textContent;
  await waitFor(() => expect(card()).toBe(goal.line));
  await waitFor(() => expect(store.live).toBe("open"));
  source.writeLine(id, "견적서 세 장을 모았어요.");
  await waitFor(() => expect(card()).toBe("견적서 세 장을 모았어요."), { timeout: 3_000 });
});

// lina-app#479
test("pressing a done card's file opens that file, not the card's item", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const source = new SyntheticSource({ cards: true, now: Math.floor(Date.now() / 1000) });
  const task = source.scene.rows.find((row) => row.id === "k-204")!;
  const run = task.kind === "task" ? task.task.runs[0].run : "";
  const view = render(<App store={new Store(source)} />);
  const find = () => view.container.querySelector<HTMLButtonElement>("[data-testid=item-card][data-item=G9] .item-card-file");
  await waitFor(() => expect(find()?.textContent).toBe("이사 체크리스트.pdf"));
  const strip = find()!;
  strip.click();
  // The file opens in the chat's sidebar (lina-app#514), over the agent's page.
  expect(decodeURIComponent(window.location.hash)).toBe(`#/talk/ag-1/runs/${run}/이사 체크리스트.pdf`);
  await waitFor(() => expect(view.getByTestId("screen-file").textContent).toContain("240"));
  expect(view.getByTestId("side-title").textContent).toBe("이사 체크리스트.pdf");
});

// lina-app#492: the goal ends, leaves the open list for the final one, and its card in the chat reads its final line.
test("a goal card in the chat shows the ended goal's final line once its event comes, with no reload", async () => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const source = new GoalSession({ cards: true, now: Math.floor(Date.now() / 1000) });
  const id = CARD_IDS.goals[0];
  const goal = source.scene.rows.find((row) => row.id === id)!;
  const store = new Store(source);
  const view = render(<App store={store} />);
  const card = () => view.container.querySelector(`[data-testid=item-card][data-item="${id}"]`);
  await waitFor(() => expect(card()?.querySelector(".item-card-status .one-line")?.textContent).toBe(goal.line));
  await waitFor(() => expect(store.live).toBe("open"));
  Object.assign(goal, { state: "done", since: Math.floor(Date.now() / 1000) });
  source.writeLine(id, "견적서 세 장을 보냈어요.");
  await waitFor(() => expect(card()?.classList.contains("is-struck")).toBe(true), { timeout: 3_000 });
  expect(card()?.querySelector(".item-card-status .one-line")?.textContent).toBe("견적서 세 장을 보냈어요.");
  expect(store.get("items")?.items.some((row) => row.id === id)).toBe(false);
});
