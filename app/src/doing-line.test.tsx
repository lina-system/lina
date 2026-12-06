import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent } from "./api/client";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";

afterEach(() => {
  vi.unstubAllGlobals();
});

async function chat(agent: string, source = new SyntheticSource()) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", `/app/#/talk/${agent}`);
  const view = render(<App store={new Store(source)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  const talk = within(view.getByTestId("agent-talk"));
  await waitFor(() => expect(talk.getByRole("textbox")).toBeTruthy());
  return talk;
}

// lina-app#467
test("an agent that keeps one open goal shows its title and its status above the field, and the line opens the activity in its sidebar", async () => {
  const talk = await chat("ag-1");
  const line = await waitFor(() => talk.getByTestId("doing-line"));
  expect(line.querySelector(".doing-title")?.textContent).toBe("릴리스 노트 정리");
  expect(line.querySelector(".doing-status")?.textContent).not.toBe("");
  expect(line.querySelector(".doing-more")).toBeNull();
  expect(talk.queryByTestId("pinned-bar")).toBeNull();
  fireEvent.click(line);
  await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/activity"));
  // The activity lists the agent's open goals, and a row opens that goal on top of it.
  const goal = await waitFor(() => within(screen.getByTestId("side-activity")).getByTestId("side-goal"));
  fireEvent.click(within(goal).getByRole("button"));
  await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/items/G1"));
  expect(screen.getByTestId("side-title").textContent).toBe("목표");
  fireEvent.click(screen.getByTestId("side-back"));
  await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/activity"));
});

test("of three open goals the line shows a goal with an open decision of the person's, and 외 2개", async () => {
  const talk = await chat("ag-3");
  const line = await waitFor(() => talk.getByTestId("doing-line"));
  expect(line.querySelector(".doing-title")?.textContent).toBe("백업 주기 점검");
  expect(line.querySelector(".doing-more")?.textContent).toBe("외 2개");
});

test("of three open goals with no decision waiting the line shows the one that changed last", async () => {
  const source = new SyntheticSource();
  const decision = source.scene.rows.find((row) => row.id === "G3")!;
  if (decision.kind === "goal") decision.goal.waits = [];
  decision.state = "running";
  source.scene.rows.find((row) => row.id === "G3-ask")!.state = "done";
  const talk = await chat("ag-3", source);
  const line = await waitFor(() => talk.getByTestId("doing-line"));
  expect(line.querySelector(".doing-title")?.textContent).toBe("분기 보고서 정리");
  expect(line.querySelector(".doing-more")?.textContent).toBe("외 2개");
});

test("with no turn running and no open goal there is no line", async () => {
  const source = new SyntheticSource();
  source.scene.rows.find((row) => row.id === "G1")!.state = "done";
  const talk = await chat("ag-1", source);
  expect(talk.queryByTestId("doing-line")).toBeNull();
});

const session = { session_id: "app-ag-1", run_id: "run-step", seq: 1, ts: 1 };

function frame(event: string, data: Record<string, unknown> = {}): AgentTalkEvent {
  return { event, data } as AgentTalkEvent;
}

function tool(event: "tool.started" | "tool.completed" | "tool.failed", call: string, step: string): AgentTalkEvent {
  return frame(event, { ...session, call_id: call, tool_name: "any_tool", preview: "", step });
}

// lina-app#467, lina#1731: the line reads the step of the newest tool that has not ended, in the app's words.
test("during a turn the line follows the tools' frames, and the turn's end takes the step away", async () => {
  const source = new SyntheticSource();
  const gates = Array.from({ length: 5 }, () => {
    let resolve!: () => void;
    const promise = new Promise<void>((done) => (resolve = done));
    return { promise, resolve };
  });
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-step" });
      yield frame("run.started", session);
      yield tool("tool.started", "c1", "running_a_command");
      await gates[0].promise;
      yield tool("tool.started", "c2", "reading_a_page");
      await gates[1].promise;
      yield tool("tool.completed", "c2", "reading_a_page");
      await gates[2].promise;
      yield tool("tool.failed", "c1", "running_a_command");
      await gates[3].promise;
      yield tool("tool.started", "c3", "a_step_of_a_newer_core");
      await gates[4].promise;
      yield tool("tool.completed", "c3", "a_step_of_a_newer_core");
      yield frame("message.started", { ...session, message: { id: "a-1", role: "assistant" } });
      yield frame("assistant.completed", { ...session, message_id: "a-1", content: "다 했어요." });
      yield frame("run.completed", { ...session, message_id: "a-1" });
      yield frame("done", session);
    })(),
  }));
  const talk = await chat("ag-1", source);
  const line = () => talk.queryByTestId("doing-line");
  const field = talk.getByRole("textbox") as HTMLTextAreaElement;
  field.value = "정리해 주세요";
  fireEvent.input(field);
  await waitFor(() => expect((talk.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
  await waitFor(() => expect(line()?.textContent).toBe("명령 실행 중"));
  // With a turn running the line is a button too: it opens the activity, which says the same step.
  expect(line()?.tagName).toBe("BUTTON");
  expect(talk.getByTestId("talk-stop")).toBeTruthy();
  gates[0].resolve();
  await waitFor(() => expect(line()?.textContent).toBe("페이지 읽는 중"));
  gates[1].resolve();
  await waitFor(() => expect(line()?.textContent).toBe("명령 실행 중"));
  gates[2].resolve();
  await waitFor(() => expect(line()?.textContent).toBe("답하는 중"));
  gates[3].resolve();
  await waitFor(() => expect(line()?.textContent).toBe("작업 중"));
  gates[4].resolve();
  await waitFor(() => expect(line()?.querySelector(".doing-title")?.textContent).toBe("릴리스 노트 정리"), { timeout: 5000 });
  // No tool name of the core is drawn.
  expect(document.querySelector("[data-testid=agent-talk]")?.textContent ?? "").not.toContain("any_tool");
});

// lina-app#485: the row of a chat that is not open reads the word its line would, from the same frames.
test("a running turn in another chat: its row reads the step, and the open chat's row reads no step", async () => {
  const source = new SyntheticSource();
  let next!: () => void;
  const gate = new Promise<void>((resolve) => (next = resolve));
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-other" });
      yield frame("run.started", session);
      yield tool("tool.started", "c1", "running_a_command");
      await gate;
      yield tool("tool.started", "c2", "reading_a_page");
      await new Promise(() => {});
    })(),
  }));
  const talk = await chat("ag-1", source);
  const row = () => document.querySelector("[data-testid=nav-talk-0] [data-testid=talk-preview]")?.textContent;
  const field = talk.getByRole("textbox") as HTMLTextAreaElement;
  field.value = "정리해 주세요";
  fireEvent.input(field);
  await waitFor(() => expect((talk.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
  await waitFor(() => expect(talk.getByTestId("doing-line").textContent).toBe("명령 실행 중"));
  expect(row()).toBe("정리해 주세요");
  act(() => navigate({ name: "talk", id: "ag-2" }));
  await waitFor(() => expect(row()).toBe("명령 실행 중"));
  next();
  await waitFor(() => expect(row()).toBe("페이지 읽는 중"));
});

// lina-app#514: the activity says the running turn's step, then the goals.
test("the activity in the sidebar reads the running turn's step above the agent's open goals", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield frame("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-act" });
      yield frame("run.started", session);
      yield tool("tool.started", "c1", "running_a_command");
      await new Promise(() => {});
    })(),
  }));
  const talk = await chat("ag-1", source);
  const field = talk.getByRole("textbox") as HTMLTextAreaElement;
  field.value = "정리해 주세요";
  fireEvent.input(field);
  await waitFor(() => expect((talk.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
  await waitFor(() => expect(talk.getByTestId("doing-line").textContent).toBe("명령 실행 중"));
  fireEvent.click(talk.getByTestId("doing-line"));
  const activity = await waitFor(() => screen.getByTestId("side-activity"));
  await waitFor(() => expect(within(activity).getByTestId("side-turn").textContent).toBe("명령 실행 중"));
  expect(within(activity).getAllByTestId("side-goal").map((row) => row.querySelector(".title")?.textContent)).toEqual(["릴리스 노트 정리"]);
  // The chat did not remount: its field kept the window.
  expect(screen.getAllByTestId("agent-talk")).toHaveLength(1);
});
