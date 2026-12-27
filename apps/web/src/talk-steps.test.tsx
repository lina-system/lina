import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { AgentTalkEvent } from "../../client/src/api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate, typeText } from "./test/helpers";

// Tool steps of a turn (docs/design/chat.md, Parts; lina#668): the live frames and the history draw the same rows.
afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

const session = { session_id: "app-ag-1", run_id: "run-steps", seq: 1, ts: 1 };
const f = (event: string, data: Record<string, unknown> = {}) => ({ event, data }) as AgentTalkEvent;
const tool = (event: "tool.started" | "tool.completed" | "tool.failed", call: string, step: string, preview: string) => f(event, { ...session, call_id: call, tool_name: "bash", preview, step });

test("a turn's steps run live above its reply, open while one runs, and fold to a summary with the failed one marked", async () => {
  const gates = Array.from({ length: 2 }, () => openGate());
  const source = new SyntheticSource();
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield f("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-steps" });
      yield f("run.started", session);
      yield tool("tool.started", "c1", "running_a_command", "restic check");
      yield tool("tool.completed", "c1", "running_a_command", "restic check");
      yield tool("tool.started", "c2", "a_step_of_a_newer_core", "x");
      await gates[0].promise;
      yield tool("tool.failed", "c2", "a_step_of_a_newer_core", "x");
      await gates[1].promise;
      yield f("message.started", { ...session, message: { id: "a-steps", role: "assistant" } });
      yield f("assistant.completed", { ...session, message_id: "a-steps", content: "메일 백업만 실패했어요." });
      yield f("run.completed", { ...session, message_id: "a-steps" });
      yield f("done", session);
    })(),
  }));
  const view = await openApp("#/talk/ag-1", { source });
  const talk = within(view.getByTestId("agent-talk"));
  typeText(talk.getByRole("textbox") as HTMLTextAreaElement, "백업 확인해 줘요");
  await waitFor(() => expect((talk.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
  const steps = await waitFor(() => talk.getByTestId("tool-steps"));
  // One still runs: the row says what is going on and how far along, and the list is open.
  await waitFor(() => expect(steps.querySelector(".step-shimmer")?.textContent).toBe("작업 중"));
  expect(steps.querySelector(".steps-time")?.textContent).toBe("1/2");
  expect(within(steps).getByRole("button").getAttribute("aria-expanded")).toBe("true");
  expect([...steps.querySelectorAll(".step")].map((s) => s.className)).toEqual(["step is-done", "step is-running"]);
  expect(steps.querySelector(".step-input")?.textContent).toBe("restic check");
  gates[0].open();
  gates[1].open();
  const reply = await waitFor(() => {
    const found = talk.getAllByTestId("talk-reply").find((r) => r.textContent?.includes("메일 백업만 실패했어요."));
    if (!found) throw new Error("no reply yet");
    return found;
  }, { timeout: 5_000 });
  const done = within(reply).getByTestId("tool-steps");
  // The reply's words come after its steps, and the finished steps fold to one summary row.
  expect(done.compareDocumentPosition(reply.querySelector(".talk-bubble")!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  await waitFor(() => expect(within(done).getByRole("button").getAttribute("aria-expanded")).toBe("false"));
  expect(done.querySelector(".steps-title")?.textContent).toBe("명령 실행 외 1개");
  fireEvent.click(within(done).getByRole("button"));
  expect([...done.querySelectorAll(".step")].map((s) => [s.className, s.querySelector(".step-name")?.textContent])).toEqual([["step is-done", "명령 실행"], ["step is-failed", "작업"]]);
});

test("a reopened chat draws the steps the history keeps with a reply, and only there", async () => {
  const source = new SyntheticSource();
  const history = await source.agentTalkHistory("ag-1");
  if (history.kind !== "data") throw new Error("no history");
  const replies = history.data.messages.filter((m) => m.role === "assistant" && m.content);
  const kept = replies.at(-1)!;
  vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ ...history, data: { ...history.data, messages: history.data.messages.map((m) => (m === kept ? { ...m, tools: [{ call_id: "k1", tool_name: "read", step: "reading_a_file", preview: "notes.md", state: "done", ms: 1200 }] } : m)) } });
  const view = await openApp("#/talk/ag-1", { source });
  const talk = within(view.getByTestId("agent-talk"));
  const steps = await waitFor(() => talk.getByTestId("tool-steps"));
  expect(talk.getAllByTestId("tool-steps")).toHaveLength(1);
  expect(steps.className).toContain("is-one");
  expect(steps.textContent).toBe("파일 보기 · notes.md1.2초");
  expect(steps.closest("[data-testid=talk-reply]")?.textContent).toContain(kept.content.split("\n")[0].slice(0, 10));
});

const ruled = async (tools: Record<string, unknown>[], read: SyntheticSource["callDecision"]) => {
  const source = new SyntheticSource(), history = await source.agentTalkHistory("ag-1");
  if (history.kind !== "data") throw new Error("no history");
  const kept = history.data.messages.filter((m) => m.role === "assistant" && m.content).at(-1)!;
  const used = tools.map((t, i) => ({ call_id: `r${i}`, tool_name: "bash", step: "running_a_command", preview: `ls ${i}`, state: "done", ...t }));
  vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ ...history, data: { ...history.data, messages: history.data.messages.map((m) => (m === kept ? { ...m, tools: used as typeof m.tools } : m)) } });
  const asked = vi.spyOn(source, "callDecision").mockImplementation(read);
  const view = await openApp("#/talk/ag-1", { source });
  const steps = await waitFor(() => within(view.getByTestId("agent-talk")).getByTestId("tool-steps"));
  return { asked, steps: within(steps) };
};
const verdict = (id: number, more: Record<string, unknown>) => ({ kind: "data", at: 0, data: { id, agent: "ag-1", conversation_id: null, kind: "allowed", what: "", choice: "", evidence: {}, standing: false, at: 0, spent_by: null, ...more } }) as Awaited<ReturnType<SyntheticSource["callDecision"]>>;

test("a call's rule is read when the owner opens that call, and says whether the call ran", async () => {
  const { asked, steps } = await ruled([{ decision: 7 }, { decision: 8, state: "failed" }, {}], async (id) => verdict(id, id === 7 ? { label: "읽기만 하는 명령" } : { kind: "blocked", label: "폴더째 삭제" }));
  fireEvent.click(steps.getByRole("button"));
  const [, first, second, ...rest] = steps.getAllByRole("button");
  expect(rest).toEqual([]);
  expect(asked).not.toHaveBeenCalled();
  fireEvent.click(first);
  await waitFor(() => expect(steps.getByTestId("step-rule").textContent).toBe("허용 · 읽기만 하는 명령"));
  expect(asked.mock.calls).toEqual([[7]]);
  fireEvent.click(first);
  expect(steps.queryByTestId("step-rule")).toBeNull();
  fireEvent.click(second);
  await waitFor(() => expect(steps.getByTestId("step-rule").textContent).toBe("실행 안 함 · 폴더째 삭제"));
});

test.each([
  ["allowed", {}, "허용"],
  ["kept", {}, "허용"],
  ["blocked", {}, "실행 안 함"],
  ["refused", {}, "실행 안 함"],
  ["allowed", { guard: "규칙" }, "실행 안 함"],
])("a %s decision with %o reads as %s", async (kind, more, word) => {
  const { steps } = await ruled([{ decision: 5 }], async (id) => verdict(id, { kind, label: "규칙", ...more }));
  fireEvent.click(steps.getByRole("button"));
  await waitFor(() => expect(steps.getByTestId("step-rule").textContent).toBe(`${word} · 규칙`));
});

test("one call alone opens straight to its rule, and a failed read says so", async () => {
  const { asked, steps } = await ruled([{ decision: 9 }], async () => ({ kind: "failed" }) as Awaited<ReturnType<SyntheticSource["callDecision"]>>);
  expect(asked).not.toHaveBeenCalled();
  fireEvent.click(steps.getByRole("button"));
  await waitFor(() => expect(steps.getByTestId("step-rule").textContent).toBe("읽기 실패"));
});

test("a kind label stands above the reply the core attached it to, from the history and from a live turn, and nowhere else", async () => {
  const source = new SyntheticSource();
  const history = await source.agentTalkHistory("ag-1");
  if (history.kind !== "data") throw new Error("no history");
  const kept = history.data.messages.filter((m) => m.role === "assistant" && m.content).at(-1)!;
  vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ ...history, data: { ...history.data, messages: history.data.messages.map((m) => (m === kept ? { ...m, kind_label: "처리하기" } : m)) } });
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield f("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-kind" });
      yield f("run.started", session);
      yield f("message.started", { ...session, message: { id: "a-kind", role: "assistant", kind_label: "코드 작업" } });
      yield f("assistant.completed", { ...session, message_id: "a-kind", content: "로그인 문제를 고칠게요." });
      yield f("message.started", { ...session, message: { id: "a-plain", role: "assistant" } });
      yield f("assistant.completed", { ...session, message_id: "a-plain", content: "끝나면 알려 줄게요." });
      yield f("run.completed", { ...session, message_id: "a-plain" });
      yield f("done", session);
    })(),
  }));
  const view = await openApp("#/talk/ag-1", { source });
  const talk = within(view.getByTestId("agent-talk"));
  const first = await waitFor(() => talk.getByTestId("kind-label"));
  expect(first.textContent).toBe("처리하기");
  expect(first.closest("[data-testid=talk-reply]")?.textContent).toContain(kept.content.slice(0, 8));
  typeText(talk.getByRole("textbox") as HTMLTextAreaElement, "로그인 고쳐 줘요");
  await waitFor(() => expect((talk.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
  await waitFor(() => expect(talk.getAllByTestId("talk-reply").some((r) => r.querySelector(".talk-bubble")?.textContent === "끝나면 알려 줄게요.")).toBe(true), { timeout: 8_000 });
  expect(talk.getAllByTestId("kind-label").map((l) => [l.textContent, l.nextElementSibling?.textContent])).toEqual([["처리하기", expect.any(String)], ["코드 작업", "로그인 문제를 고칠게요."]]);
});

type Kept = Record<string, unknown>;
const usedTool = (tool_name: string, step: string, preview: string, state = "done"): Kept => ({ call_id: `${tool_name}-${preview}-${state}`, tool_name, step, preview, state, ms: 20 });
const reopened = async (extra: readonly Kept[]) => {
  const source = new SyntheticSource(), history = await source.agentTalkHistory("ag-1");
  if (history.kind !== "data") throw new Error("no history");
  const messages = extra.map((m, i) => ({ id: `x-${i}`, timestamp: 1_000 + i, ...m })) as unknown as typeof history.data.messages;
  vi.spyOn(source, "agentTalkHistory").mockResolvedValue({ ...history, data: { ...history.data, messages } });
  const view = await openApp("#/talk/ag-1", { source });
  const talk = within(view.getByTestId("agent-talk"));
  await talk.findByText(String(extra.at(-1)!.content));
  return talk;
};
const asks = { role: "user", content: "부탁해요", state: "complete" };

test("the agent's note on the kind of task is no step, and its label shows only when the turn started something (lina#2954)", async () => {
  const note = usedTool("kind", "other", "write"), read = usedTool("read", "reading_a_file", "notes.md");
  const talk = await reopened([
    asks, { role: "assistant", content: "말로만 답했어요.", kind_label: "운영 처리하기", tools: [note] },
    asks, { role: "assistant", content: "읽기만 했어요.", kind_label: "운영 처리하기", tools: [note, read, usedTool("bash", "running_a_command", "rm x", "failed")] },
    asks, { role: "assistant", content: "먼저 볼게요.", tools: [note] }, { role: "assistant", content: "명령을 돌렸어요.", kind_label: "운영 처리하기", tools: [usedTool("bash", "running_a_command", "ls")] },
  ]);
  expect(talk.getAllByTestId("kind-label").map((l) => l.closest("[data-testid=talk-reply]")?.querySelector(".talk-bubble")?.textContent)).toEqual(["명령을 돌렸어요."]);
  expect(talk.getAllByTestId("tool-steps").map((s) => s.querySelector(".steps-title, .step-name")?.textContent)).toEqual(["파일 보기 외 1개", "명령 실행"]);
});

test("a live note on the kind of task shows no step while it runs or after (lina#2954)", async () => {
  const gate = openGate(), source = new SyntheticSource();
  const note = (event: "tool.started" | "tool.completed") => f(event, { ...session, call_id: "n1", tool_name: "kind", preview: "write", step: "other" });
  vi.spyOn(source, "agentTalk").mockImplementation(async () => ({
    ok: true as const,
    events: (async function* () {
      yield f("talk.started", { agent: "ag-1", session_id: session.session_id, message_id: "u-note" });
      yield f("run.started", session);
      yield note("tool.started");
      await gate.promise;
      yield note("tool.completed");
      yield f("message.started", { ...session, message: { id: "a-note", role: "assistant", kind_label: "운영 처리하기" } });
      yield f("assistant.completed", { ...session, message_id: "a-note", content: "말로 답할게요." });
      yield f("run.completed", { ...session, message_id: "a-note" });
      yield f("done", session);
    })(),
  }));
  const view = await openApp("#/talk/ag-1", { source }), talk = within(view.getByTestId("agent-talk"));
  typeText(talk.getByRole("textbox") as HTMLTextAreaElement, "어떻게 생각해요?");
  await waitFor(() => expect((talk.getByRole("button", { name: "보내기" }) as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
  await waitFor(() => expect(talk.getByTestId("doing-line").textContent).toBe("답하는 중"));
  expect(talk.queryByTestId("tool-steps")).toBeNull();
  gate.open();
  await waitFor(() => expect(talk.getByText("말로 답할게요.")).toBeTruthy(), { timeout: 5_000 });
  expect([talk.queryByTestId("tool-steps"), talk.queryByTestId("kind-label")]).toEqual([null, null]);
});

test("a line the agent keeps reads as remembered, and only a refused try that was kept in the end goes (lina#2954)", async () => {
  const keep = (preview: string, state?: string) => usedTool("remember", "memory", preview, state);
  const talk = await reopened([
    asks, { role: "assistant", content: "", tools: [keep("준은 아침마다 녹차를 마신다", "failed")] }, { role: "assistant", content: "기억해 둘게요.", tools: [keep("준은 요즘 아침마다 녹차를 마신다")] },
    asks, { role: "assistant", content: "하나는 못 했어요.", tools: [keep("금고 번호는 비밀이다", "failed"), keep("준은 서울에 산다")] },
    asks, { role: "assistant", content: "찾아봤어요.", tools: [usedTool("search", "memory", "녹차")] },
  ]);
  const [kept, mixed, searched, ...rest] = talk.getAllByTestId("tool-steps");
  expect(rest).toEqual([]);
  expect(kept.textContent).toBe("기억함 · 준은 요즘 아침마다 녹차를 마신다0.0초");
  fireEvent.click(within(mixed).getByRole("button"));
  expect([...mixed.querySelectorAll(".step")].map((s) => [s.querySelector(".step-name")?.textContent, s.querySelector(".steps-time")?.textContent])).toEqual([["기억하는 중", "실패 · 0.0초"], ["기억함", "0.0초"]]);
  expect(searched.querySelector(".step-name")?.textContent).toBe("기억 찾기");
});

test("an answered card stands after the message that announced it and before what the agent said once it knew (lina#2954)", async () => {
  const talk = await reopened([
    asks,
    { role: "approval", content: "recursive delete", target: "", question: { options: ["approve", "reject"], recommend: null, state: "answered", answer: "approve", answered_by: "person", answered_at: 1_002.5 } },
    { role: "assistant", content: "확인할 카드가 있어요." },
    { role: "assistant", content: "이제 지웠어요." },
  ]);
  const rows = [...talk.getByRole("list", { name: "대화" }).querySelectorAll("[data-testid=talk-answered], [data-testid=talk-reply]")];
  expect(rows.map((row) => row.matches("[data-testid=talk-answered]") ? "card" : row.querySelector(".talk-bubble")?.textContent)).toEqual(["확인할 카드가 있어요.", "card", "이제 지웠어요."]);
});
