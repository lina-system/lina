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
