import { act, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// lina-app#461: a failed turn shows one line in the app's words for the cause its `error` frame names (lina#1720).

const TIMERS: Parameters<typeof vi.useFakeTimers>[0] = { toFake: ["Date", "setInterval", "clearInterval", "setTimeout", "clearTimeout"] };
const session = { session_id: "app-ag-1", run_id: "run-test", seq: 1, ts: 1 };
const frame = (event: string, data: Record<string, unknown>) => ({ event, data }) as AgentTalkEvent;

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function flush() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
}

/** Opens the chat with ag-1, sends one message whose turn ends with `error` carrying `failure`, and returns the window. */
async function failTurn(failure: Record<string, unknown>) {
  vi.useFakeTimers(TIMERS);
  vi.setSystemTime(new Date(2026, 11, 4, 12, 0));
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  const source = new SyntheticSource();
  const talk = vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-1" });
      yield frame("run.started", session);
      yield frame("error", { ...session, ...failure });
      yield frame("done", session);
    })(),
  }));
  window.history.replaceState(null, "", "/app/#/talk/ag-1");
  const view = render(<App store={new Store(source)} />);
  await flush();
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  const box = within(view.getByTestId("agent-talk"));
  const field = box.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
  field.value = "보고서 정리해 줘";
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
  await flush();
  return { box, field, talk };
}

const at1405 = new Date(2026, 11, 4, 14, 5).getTime() / 1000;

test.each([
  [{ cause: "refused" }, "모델이 요청을 거절함"],
  [{ cause: "unreachable" }, "모델에 연결 안 됨"],
  [{ cause: "limit" }, "사용 한도 도달"],
  [{ cause: "limit", resets_at: at1405 }, "사용 한도 도달 · 14:05에 풀림"],
  [{ cause: "ended_early" }, "답이 중간에 끊김"],
  [{ cause: "store" }, "대화를 저장하지 못함"],
  [{ cause: "overloaded" }, "답을 받지 못함"],
  [{}, "답을 받지 못함"],
])("a turn that fails with %j shows %s and none of the core's text", async (failure, line) => {
  const { box } = await failTurn({ ...failure, message: "HTTP 429 from gateway: model gpt-x is out of quota" });
  expect(box.getByTestId("write-error").textContent).toBe(line);
  expect(document.body.textContent).not.toContain("gpt-x");
});

test("the failed message stays where it was sent and can be sent again", async () => {
  const { box, field, talk } = await failTurn({ cause: "unreachable" });
  const mine = () => box.getAllByTestId("talk-mine").map((line) => line.querySelector(".talk-bubble")?.textContent);
  expect(mine().at(-1)).toBe("보고서 정리해 줘");
  field.value = "보고서 정리해 줘";
  fireEvent.input(field);
  fireEvent.click(box.getByRole("button", { name: "보내기" }));
  await flush();
  expect(talk).toHaveBeenCalledTimes(2);
  expect(mine().slice(-2)).toEqual(["보고서 정리해 줘", "보고서 정리해 줘"]);
});
