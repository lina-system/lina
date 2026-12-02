import { act, render } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { LIVE_SETTLE_MS } from "./data/live";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#172: UI QA round 9, the chrome of the three tabs.
const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

/** Every word the freshness line shows from now on, however briefly. */
function wordsOf(view: ReturnType<typeof render>): string[] {
  const line = () => view.queryByTestId("freshness-line")?.textContent ?? "";
  const words = [line()];
  new MutationObserver(() => {
    if (words.at(-1) !== line()) words.push(line());
  }).observe(view.container, { subtree: true, childList: true, characterData: true });
  return words;
}

// Item 2: the live hub's stream opened a few seconds after the first read (the 대화 rows held the browser's connections),
// and the head read 갱신 지연 for a stream that had never been open.
test("a stream that connects 3 s after the first read reads 연결 중 until then, never 갱신 지연", async () => {
  vi.useFakeTimers(TIMERS);
  setWide(true);
  window.history.replaceState(null, "", "/app/#/inbox");
  const source = new SyntheticSource({ live: "down" });
  const view = render(<App store={new Store(source)} />);
  const words = wordsOf(view);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(500);
  });
  expect(view.getByTestId("freshness-line").textContent).toBe("연결 중");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(3_000 - 500);
  });
  source.setStreamDown(false);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS * 4);
  });
  expect(view.getByTestId("freshness-line").textContent).toBe("");
  expect(words.filter((word) => word !== "불러오는 중")).toEqual(["연결 중", ""]);
});

test("a connected stream that goes silent reads 갱신 지연 only after the settle time", async () => {
  vi.useFakeTimers(TIMERS);
  setWide(true);
  window.history.replaceState(null, "", "/app/#/inbox");
  const source = new SyntheticSource();
  const view = render(<App store={new Store(source)} />);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(100);
  });
  expect(view.getByTestId("freshness-line").textContent).toBe("");
  source.setStreamDown(true);
  await act(async () => source.dropStreams());
  await act(async () => {
    await vi.advanceTimersByTimeAsync(LIVE_SETTLE_MS - 1);
  });
  expect(view.getByTestId("freshness-line").textContent).toBe("");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(view.getByTestId("freshness-line").textContent).toBe("갱신 지연");
});
