import { render, waitFor, within } from "@testing-library/preact";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { Store } from "./data/store";
import { STATE_WORD, W } from "./words";

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

async function open(hash: string, source: SyntheticSource, wide = true) {
  setWide(wide);
  window.history.replaceState(null, "", `/app/${hash}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  return view;
}



describe("work tab rows (lina-app#148)", () => {
  beforeEach(() => setWide(true));

  test("planned cards are a 예정 group under 진행 중, its head counting its rows; the header is 작업", async () => {
    const view = await open("#/running", new SyntheticSource());
    expect(view.getByTestId("screen-title").textContent).toBe(W.tabWork);
    const planned = view.getByTestId("section-planned");
    expect(view.getByTestId("head-planned").querySelector("span")?.textContent).toBe(STATE_WORD.planned);
    expect(Number(view.getByTestId("head-planned").querySelector("[data-testid=count]")?.textContent)).toBe(planned.querySelectorAll("[data-testid=row]").length);
    expect(planned.querySelectorAll("[data-testid=row]").length).toBeGreaterThan(0);
    expect(view.getByTestId("section-active").compareDocumentPosition(planned) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  test("with nothing running and something stopped or planned, 진행 중 0 stands as one line", async () => {
    const view = await open("#/running", new SyntheticSource({ noRunning: true }));
    const head = view.getByTestId("head-active");
    expect(head.querySelector("span")?.textContent).toBe(W.agentRunning);
    expect(head.querySelector("[data-testid=count]")?.textContent).toBe("0");
    expect(view.getByTestId("section-active").querySelectorAll("[data-testid=row]")).toHaveLength(0);
  });
});

// lina-app#152: the first screen shows what runs and what the owner must do before the stopped work, which is capped.
describe("work tab first screen (lina-app#152)", () => {
  beforeEach(() => setWide(false));

  const rowsOf = (view: Awaited<ReturnType<typeof open>>, name: string) => within(view.getByRole("list", { name })).queryAllByTestId("row");

  test("with three to-dos or fewer and five stopped cards or fewer, every row shows and no fold is drawn", async () => {
    const view = await open("#/running", new SyntheticSource(), false);
    expect(within(view.getByTestId("head-mine")).getByTestId("count").textContent).toBe(String(rowsOf(view, W.mine).length));
    expect(rowsOf(view, W.mine).length).toBeGreaterThan(0);
    expect(view.queryByRole("button", { name: new RegExp(W.more(1).replace("1", "\\d+")) })).toBeNull();
  });
});
