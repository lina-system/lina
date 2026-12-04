import { act, render } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { nowSeconds } from "./data/source";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";

// lina-app#340: a 대화 window whose history read failed while the core was away kept 지난 대화를 읽지 못함 after the
// stream came back, until a message was sent.
const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
});

class Away extends SyntheticSource {
  away = false;
  override async agentTalkHistory(agent: string) {
    if (this.away) return { kind: "failed" as const, offline: true, at: nowSeconds() };
    return super.agentTalkHistory(agent);
  }
}

async function step(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

test("after a reconnect the window reads its history again and the error line goes, with no message sent", async () => {
  vi.useFakeTimers(TIMERS);
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: false, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/todos");
  const source = new Away({ now: Math.floor(Date.now() / 1000) });
  const view = render(<App store={new Store(source)} />);
  await step(5_000);

  // The core goes away: the stream drops and cannot reconnect, and the window opened now cannot read its history.
  source.away = true;
  source.setStreamDown(true);
  source.dropStreams();
  await act(async () => navigate("#/talk/ag-1"));
  await step(1_000);
  expect(view.getByTestId("no-turns").textContent).toBe("지난 대화를 읽지 못함");

  source.away = false;
  source.setStreamDown(false);
  await step(60_000);
  await step(1_000);
  expect(view.queryByTestId("no-turns")).toBeNull();
  expect(view.getAllByTestId("talk-reply")).toHaveLength(1);
  expect(view.getAllByTestId("talk-mine")).toHaveLength(1);
});
