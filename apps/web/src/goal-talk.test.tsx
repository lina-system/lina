import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { clearChats, type GoalSend, keptChats, type Sent, type ThreadLine, withGoalSends, withTurns } from "./screens/talk";
import { NO_ATTACHED } from "./screens/talk-attach";
import { approvalOf } from "./fixtures/approvals";
import { navigate } from "./router";
import type { RouteName, Routes, TodoItem } from "../../client/src/api/client";
import type { AgentTalkResult, ReadResult } from "../../client/src/data/source";
import { makeRun, makeTask, openApp, openGate, typeText } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  localStorage.clear();
});

// Quoting a goal's card in the chat points the chat's one write field at that goal for one message (lina#800). Nothing
// else does: not the goal open in the panel, not a card elsewhere, not a new question. Quoting it again, or the mark
// above the field, takes it back. The to-do list scene puts the agent's open goals in its chat as cards.
const quoteOf = (title: string) => `${title} 인용`, clearTarget = "목표 지정 해제";

async function chat(source: SyntheticSource, hash = "#/talk/ag-1") {
  const view = await openApp(hash, { source });
  const talk = within(view.getByTestId("agent-talk"));
  return { view, talk };
}

const quote = (talk: ReturnType<typeof within>, title: string) => talk.findByRole("button", { name: quoteOf(title) });
const field = (talk: ReturnType<typeof within>) => talk.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement;
const form = (talk: ReturnType<typeof within>) => field(talk).closest(".talk-form") as HTMLElement;

const png = () => new File([new Uint8Array(8)], "a.png", { type: "image/png" });
async function attachPicture(talk: ReturnType<typeof within>) {
  fireEvent.change(talk.getByTestId("talk-picker"), { target: { files: [png()] } });
  await waitFor(() => expect(talk.queryAllByTestId("attach-picture").length).toBeGreaterThan(0));
}
// The person's lines that show what they attached and name the goal they went to.
const attachedToGoal = (talk: ReturnType<typeof within>) => talk.queryAllByTestId("talk-mine").filter((each: HTMLElement) => within(each).queryByTestId("talk-sent") && within(each).queryByTestId("talk-to-goal"));
const goalCards = (talk: ReturnType<typeof within>, id: string) => talk.queryAllByTestId("item-card").filter((each: HTMLElement) => each.getAttribute("data-item") === id);

function send(talk: ReturnType<typeof within>, text: string) {
  typeText(field(talk), text);
  fireEvent.click(talk.getByRole("button", { name: "보내기" }));
}

describe("a message to one goal, by quoting its card in the chat", () => {
  test("quoted, the next message goes to that goal once, then the field writes to the agent again", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    const target = await waitFor(() => talk.getByTestId("talk-target"));
    expect(target.textContent).toContain("릴리스 노트 정리");
    expect((await quote(talk, "릴리스 노트 정리")).getAttribute("aria-pressed")).toBe("true");
    expect(talk.queryByTestId("doing-line")).toBeNull();
    expect(form(talk).textContent!.split("릴리스 노트 정리").length - 1).toBe(1);
    send(talk, "깨지는 변경은 맨 위에 올려 주세요");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect([item.mock.calls[0][0], item.mock.calls[0][1].parts]).toEqual(["G1", [{ type: "text", text: "깨지는 변경은 맨 위에 올려 주세요" }]]);
    expect(agent).not.toHaveBeenCalled();
    await waitFor(() => expect(talk.queryByTestId("talk-target")).toBeNull());
    expect(talk.getByTestId("doing-line").textContent).toContain("릴리스 노트 정리");
    expect(form(talk).textContent).not.toContain("보낼 곳");
    send(talk, "오늘 점심은 뭐예요?");
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).toHaveBeenCalledTimes(1);
  });

  test("the quoted goal stays the target while another goal is running, and the one row above the field names only it", async () => {
    const source = new SyntheticSource({ todoList: true });
    source.scene.rows.find((row) => row.id === "G4")!.state = "running";
    const item = vi.spyOn(source, "talk");
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "온보딩 문서 갱신"));
    await waitFor(() => expect(talk.getByTestId("talk-target").textContent).toContain("온보딩 문서 갱신"));
    expect(talk.queryByTestId("doing-line")).toBeNull();
    expect(form(talk).textContent).not.toContain("릴리스 노트 정리");
    send(talk, "새 가이드에 설치 화면도 넣어 주세요");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G4");
    await waitFor(() => expect(talk.getByTestId("doing-line").textContent).toContain("릴리스 노트 정리"));
    expect(talk.queryByTestId("talk-target")).toBeNull();
  });

  test("opening the goal beside the chat points nothing at it, and its detail offers no way to", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { talk } = await chat(source, "#/talk/ag-1/items/G1");
    const side = within(await waitFor(() => screen.getByTestId("side-panel")));
    expect(side.queryByTestId("goal-quote")).toBeNull();
    expect(side.queryByRole("button", { name: "이 목표에 말하기" })).toBeNull();
    expect(talk.queryByTestId("talk-target")).toBeNull();
    send(talk, "이건 기본 대화로");
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).not.toHaveBeenCalled();
  });

  test("quoted again, or cleared, or left with an empty field, the target is gone and the draft stays in the field", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    typeText(field(talk), "이건 기본 대화로");
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    await waitFor(() => expect(talk.queryByTestId("talk-target")).toBeNull());
    expect(field(talk).value).toBe("이건 기본 대화로");

    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    fireEvent.click(await waitFor(() => talk.getByRole("button", { name: clearTarget })));
    expect(talk.queryByTestId("talk-target")).toBeNull();
    expect(field(talk).value).toBe("이건 기본 대화로");
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).not.toHaveBeenCalled();

    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    await waitFor(() => talk.getByTestId("talk-target"));
    await act(async () => navigate({ name: "talk", id: "ag-2" }));
    await act(async () => navigate({ name: "talk", id: "ag-1" }));
    const back = within(await waitFor(() => screen.getByTestId("agent-talk")));
    await waitFor(() => expect(back.getByRole("textbox", { name: "메시지" })).toBeTruthy());
    expect(back.queryByTestId("talk-target")).toBeNull();
  });

  test.each(["", "기존 초안"])("a failed refresh keeps the goal and blocks delivery until recovery with draft '%s'", async text => {
    class InterruptedList extends SyntheticSource {
      failing = false;
      override async read<N extends RouteName>(name: N, id?: string): Promise<ReadResult<Routes[N]>> {
        if (this.failing && name === "items" && id === undefined) return { kind: "failed", offline: false, at: this.scene.now };
        return super.read(name, id);
      }
    }
    const source = new InterruptedList({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    if (text) typeText(field(talk), text);
    source.failing = true;
    await act(async () => { await view.store.refresh(); });
    if (!text) typeText(field(talk), "새 초안");
    fireEvent.keyDown(field(talk), { key: "Enter" });
    expect(agent).not.toHaveBeenCalled();
    expect(item).not.toHaveBeenCalled();
    expect(talk.getByTestId("talk-target").textContent).toContain("릴리스 노트 정리");
    expect(talk.getByRole("button", { name: "보내기" }).hasAttribute("disabled")).toBe(true);
    source.failing = false;
    await act(async () => { await view.store.refresh(); });
    expect(field(talk).value).toBe(text || "새 초안");
    expect(item).not.toHaveBeenCalled();
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G1");
    expect(agent).not.toHaveBeenCalled();
  });

  class ClosingGoal extends SyntheticSource {
    closeItem(id: string, state: "done" | "stopped" = "done") {
      const item = this.scene.rows.find(row => row.id === id)!;
      item.state = state;
      this.changed({ source: "goals", kind: item.kind, id });
    }
  }

  test.each([false, true])("a picture still loading when its goal closes needs a fresh choice and Send (queued: %s)", async queued => {
    const source = new ClosingGoal({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    const read = FileReader.prototype.readAsDataURL, gate = openGate();
    vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementationOnce(function (this: FileReader, file) {
      void gate.promise.then(() => read.call(this, file));
    });
    fireEvent.change(talk.getByTestId("talk-picker"), { target: { files: [png()] } });
    const sendButton = talk.getByRole("button", { name: "보내기" });
    expect(sendButton.hasAttribute("disabled")).toBe(false);
    if (queued) fireEvent.click(sendButton);
    source.closeItem("G1");
    await act(async () => { await view.store.refresh(); });
    gate.open();
    await talk.findByTestId("attach-picture");
    expect(sendButton.hasAttribute("disabled")).toBe(true);
    expect(agent).not.toHaveBeenCalled();
    expect(item).not.toHaveBeenCalled();
    fireEvent.click(talk.getByRole("button", { name: "일반 대화 선택" }));
    expect(agent).not.toHaveBeenCalled();
    fireEvent.click(sendButton);
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(agent.mock.calls[0][1].parts.map(part => part.type)).toEqual(["image"]);
  });

  test("a goal that closes before an ID conflict keeps the draft without a second send", async () => {
    const source = new ClosingGoal({ todoList: true }), gate = openGate();
    const item = vi.spyOn(source, "talk").mockImplementationOnce(async () => {
      await gate.promise;
      return { ok: false, status: 409, code: "id_in_use" };
    });
    const agent = vi.spyOn(source, "agentTalk");
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    fireEvent.change(talk.getByTestId("talk-picker"), { target: { files: [png()] } });
    await talk.findByTestId("attach-picture");
    send(talk, "초안");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    source.closeItem("G1");
    await act(async () => { await view.store.refresh(); });
    await act(async () => gate.open());
    await waitFor(() => expect(field(talk).value).toBe("초안"));
    expect(talk.getByTestId("attach-picture")).toBeTruthy();
    expect(item).toHaveBeenCalledTimes(1);
    expect(agent).not.toHaveBeenCalled();
  });

  test("a goal moved before the list updates cannot take a second send after an ID conflict", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk").mockImplementationOnce(async () => {
      source.scene.rows.find(row => row.id === "G1")!.agent = "ag-2";
      return { ok: false, status: 409, code: "id_in_use" };
    });
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "초안");
    await waitFor(() => expect(field(talk).value).toBe("초안"));
    expect(item).toHaveBeenCalledTimes(1);
    expect(agent).not.toHaveBeenCalled();
  });

  test.each(["goal_unavailable", "id_in_use"])("a conflict and a lost reply keep the goal, agent and attachment after %s", async code => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk")
      .mockResolvedValueOnce({ ok: false, status: 409, code: "id_in_use" })
      .mockResolvedValueOnce({ ok: false, status: 0, code: null })
      .mockResolvedValueOnce({ ok: false, status: 409, code });
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    fireEvent.change(talk.getByTestId("talk-picker"), { target: { files: [png()] } });
    await talk.findByTestId("attach-picture");
    send(talk, "초안");
    fireEvent.click(await talk.findByTestId("talk-resend"));
    await waitFor(() => expect(field(talk).value).toBe("초안"));
    expect(talk.getByTestId("attach-picture")).toBeTruthy();
    expect(item.mock.calls.map(([goal]) => goal)).toEqual(["G1", "G1", "G1"]);
    const [[, first], [, next], [, retry]] = item.mock.calls;
    expect(first.expected_agent).toBe("ag-1");
    expect(next.id).not.toBe(first.id);
    expect(next).toEqual({ ...first, id: next.id });
    expect(retry).toEqual(next);
    expect(agent).not.toHaveBeenCalled();
  });

  test("choosing ordinary chat clears the goal restored by a late refusal", async () => {
    const source = new ClosingGoal({ todoList: true }), gate = openGate();
    source.scene.rows.find(row => row.id === "G4")!.state = "running";
    const item = vi.spyOn(source, "talk").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status: 429, code: null }; });
    const agent = vi.spyOn(source, "agentTalk");
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "첫 번째 초안");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    fireEvent.click(await quote(talk, "온보딩 문서 갱신"));
    typeText(field(talk), "두 번째 초안");
    source.closeItem("G4");
    await act(async () => { await view.store.refresh(); });
    await talk.findByRole("button", { name: "일반 대화 선택" });
    typeText(field(talk), "");
    await act(async () => gate.open());
    await waitFor(() => expect(field(talk).value).toBe("첫 번째 초안"));
    fireEvent.click(talk.getByRole("button", { name: "일반 대화 선택" }));
    expect(talk.queryByTestId("talk-target")).toBeNull();
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(agent.mock.calls[0][1].parts).toEqual([{ type: "text", text: "첫 번째 초안" }]);
    expect(item).toHaveBeenCalledTimes(1);
  });

  test("a live run waiting for input keeps its goal available for quoting and retry after a sibling stops", async () => {
    const source = new SyntheticSource({ todoList: true });
    source.scene.rows.find(row => row.id === "G1")!.state = "waiting";
    source.scene.rows.find(row => row.id === "k-101")!.state = "stopped";
    source.scene.rows.push(makeTask({ agent: "ag-1", goal_id: "G1", state: "waiting", detail: ["보낼까요?"],
      task: { n: 2, runs: [makeRun({ state: "running", mid_state: "awaiting_input" })] } }));
    const item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const { talk } = await chat(source);
    await talk.findByRole("textbox");
    expect(talk.getByTestId("doing-line").textContent).toContain("릴리스 노트 정리");
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "그대로 보내 주세요");
    fireEvent.click(await talk.findByTestId("talk-resend"));
    await waitFor(() => expect(item.mock.calls.map(([id]) => id)).toEqual(["G1", "G1"]));
  });

  test.each(["done", "stopped", "last task stopped"] as const)("retry and the next draft wait for a new goal (%s)", async state => {
    const source = new ClosingGoal({ todoList: true });
    source.scene.rows.find(row => row.id === "G4")!.state = "running";
    const item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const agent = vi.spyOn(source, "agentTalk");
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "변경 목록을 확인해 주세요");
    await talk.findByTestId("talk-resend");
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    typeText(field(talk), "일정도 확인해 주세요");
    if (state === "last task stopped") source.closeItem("k-101", "stopped");
    else source.closeItem("G1", state);
    await act(async () => { await view.store.refresh(); });
    expect(talk.queryByRole("button", { name: quoteOf("릴리스 노트 정리") })).toBeNull();
    fireEvent.click(talk.getByTestId("talk-resend"));
    fireEvent.keyDown(field(talk), { key: "Enter" });
    expect(item).toHaveBeenCalledTimes(1);
    expect(agent).not.toHaveBeenCalled();
    expect(talk.getByTestId("talk-resend").hasAttribute("disabled")).toBe(true);
    expect(talk.getByRole("button", { name: "보내기" }).hasAttribute("disabled")).toBe(true);
    expect(field(talk).value).toBe("일정도 확인해 주세요");
    fireEvent.click(talk.getByTestId("choose-goal"));
    fireEvent.click(within(talk.getByTestId("goal-options")).getByRole("button", { name: "온보딩 문서 갱신" }));
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(2));
    expect(item.mock.calls[1][0]).toBe("G4");
    expect(agent).not.toHaveBeenCalled();
  });

  test("a goal draft whose goal closed while another agent was open needs an explicit choice of ordinary chat", async () => {
    const source = new ClosingGoal({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    typeText(field(talk), "일정을 알려 주세요");
    await act(async () => navigate({ name: "talk", id: "ag-2" }));
    source.closeItem("G1");
    await act(async () => navigate({ name: "talk", id: "ag-1" }));
    const back = within(await screen.findByTestId("agent-talk"));
    await waitFor(() => expect(field(back).value).toBe("일정을 알려 주세요"));
    fireEvent.keyDown(field(back), { key: "Enter" });
    await back.findByRole("button", { name: "일반 대화 선택" });
    fireEvent.keyDown(field(back), { key: "Enter" });
    expect(agent).not.toHaveBeenCalled();
    expect(back.queryByTestId("talk-target")).toBeNull();
    fireEvent.click(back.getByRole("button", { name: "일반 대화 선택" }));
    fireEvent.click(back.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    expect(item).not.toHaveBeenCalled();
  });

  test("a draft whose goal closed meanwhile goes to the open goal chosen next, once", async () => {
    const source = new ClosingGoal({ todoList: true }), item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    source.scene.rows.find((row) => row.id === "G4")!.state = "running";
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    typeText(field(talk), "일정을 알려 주세요");
    source.closeItem("G1");
    await act(async () => { await view.store.refresh(); });
    await talk.findByRole("button", { name: "일반 대화 선택" });
    fireEvent.click(await quote(talk, "온보딩 문서 갱신"));
    await waitFor(() => expect(talk.queryByRole("button", { name: "일반 대화 선택" })).toBeNull());
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G4");
    expect(agent).not.toHaveBeenCalled();
  });

  test("clearing a goal before its source loads never restores that goal or moves the source", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
    let finish = () => {};
    const pending = new Promise<void>((resolve) => { finish = resolve; });
    vi.spyOn(source, "deskAccess").mockImplementation(async () => {
      await pending;
      return { ok: true, file: "first", agents: [] };
    });
    vi.spyOn(source, "deskFile").mockResolvedValue({ ok: true, kind: "bytes", size: 4, blob: new Blob(["news"]), etag: `"${"a".repeat(40)}"` });
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    const picker = await talk.findByLabelText("데스크 출처 선택");
    fireEvent.change(picker, { target: { value: within(picker).getAllByRole("option")[1].textContent } });
    await talk.findByLabelText("출처 해제");
    send(talk, "검토 요청");
    expect(item).not.toHaveBeenCalled();
    fireEvent.click(talk.getByLabelText(clearTarget));
    await act(async () => { finish(); await pending; });
    expect(talk.queryByTestId("talk-target")).toBeNull();
    expect(field(talk).value).toBe("검토 요청");
    expect(agent).not.toHaveBeenCalled();
  });

  test("a Desk source is pinned to one explicitly selected goal and one transport retry", async () => {
    const source = new SyntheticSource({ todoList: true });
    const item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const agent = vi.spyOn(source, "agentTalk");
    const version = "a".repeat(40);
    vi.spyOn(source, "deskAccess").mockResolvedValue({ ok: true, file: "first", agents: [] });
    vi.spyOn(source, "deskFile").mockResolvedValue({ ok: true, kind: "bytes", size: 4, blob: new Blob(["news"]), etag: `"${version}"` });
    const { talk } = await chat(source);
    expect(talk.queryByLabelText("데스크 출처 선택")).toBeNull();
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    const pick = await talk.findByLabelText("데스크 출처 선택");
    const name = within(pick).getAllByRole("option")[1].textContent ?? "";
    fireEvent.change(pick, { target: { value: name } });
    await talk.findByText(`${name} ×`);
    expect(item).not.toHaveBeenCalled();
    expect(agent).not.toHaveBeenCalled();
    send(talk, "이 공지를 반영해 주세요");
    fireEvent.click(await talk.findByTestId("talk-resend"));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(2));
    const [repo, ...parts] = name.split("/");
    expect(item.mock.calls[0][1].goal_source).toEqual({ goal: "G1", file: { repo, path: parts.join("/") }, identity: "first", version });
    expect(item.mock.calls[1]).toEqual(item.mock.calls[0]);
    expect(talk.queryByTestId("talk-target")).toBeNull();
    send(talk, "다음 질문");
    await waitFor(() => expect(agent).toHaveBeenCalledOnce());
    expect(agent.mock.calls[0][1].goal_source).toBeUndefined();
    expect(agent.mock.calls[0][1].expected_agent).toBeUndefined();
  });

  test("a send nobody answered is tried again under the same id, to the same goal, and never to the agent", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "깨지는 변경은 맨 위에 올려 주세요");
    fireEvent.click(await talk.findByTestId("talk-resend"));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(2));
    expect(item.mock.calls.map(([goal]) => goal)).toEqual(["G1", "G1"]);
    expect(item.mock.calls[1][1].id).toBe(item.mock.calls[0][1].id);
    await waitFor(() => expect(talk.queryByTestId("talk-unsent")).toBeNull());
    expect(talk.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes("깨지는 변경은 맨 위에 올려 주세요"))).toHaveLength(1);
    expect(agent).not.toHaveBeenCalled();
    expect(talk.queryByTestId("talk-target")).toBeNull();
  });

  test("the same words sent to a goal twice are two messages: the second, not delivered, keeps its line and its resend", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk");
    const { talk } = await chat(source);
    const words = "릴리스 날짜도 적어 주세요";
    const mine = () => talk.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes(words));
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, words);
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(mine()).toHaveLength(1));
    await act(async () => {});

    item.mockResolvedValueOnce({ ok: false, status: 0, code: null });
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, words);
    await waitFor(() => expect(item).toHaveBeenCalledTimes(2));
    await talk.findByTestId("talk-unsent");
    await waitFor(() => expect(mine()).toHaveLength(2));
    expect(item.mock.calls[1][1].id).not.toBe(item.mock.calls[0][1].id);

    fireEvent.click(await talk.findByTestId("talk-resend"));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(3));
    expect(item.mock.calls.map(([goal]) => goal)).toEqual(["G1", "G1", "G1"]);
    expect(item.mock.calls[2][1].id).toBe(item.mock.calls[1][1].id);
    await waitFor(() => expect(talk.queryByTestId("talk-unsent")).toBeNull());
    expect(mine()).toHaveLength(2);
    expect(agent).not.toHaveBeenCalled();
  });

  test("a goal send that did not reach the core keeps its line and its resend when the chat is left for another agent and opened again", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const { talk } = await chat(source);
    const words = "표지 사진은 나중에 바꿀게요";
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, words);
    await talk.findByTestId("talk-resend");

    await act(async () => navigate({ name: "talk", id: "ag-2" }));
    await act(async () => navigate({ name: "talk", id: "ag-1" }));
    const back = within(await waitFor(() => screen.getByTestId("agent-talk")));
    fireEvent.click(await back.findByTestId("talk-resend"));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(2));
    expect(item.mock.calls.map(([goal]) => goal)).toEqual(["G1", "G1"]);
    expect(item.mock.calls[1][1].id).toBe(item.mock.calls[0][1].id);
    await waitFor(() => expect(back.queryByTestId("talk-unsent")).toBeNull());
    expect(back.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes(words))).toHaveLength(1);
    expect(agent).not.toHaveBeenCalled();
  });

  test("a goal send refused after the chat was left comes back to the empty field with its goal when the chat opens again, and never goes to the agent", async () => {
    const source = new SyntheticSource({ todoList: true }), gate = openGate(), refused: AgentTalkResult = { ok: false, status: 429, code: null };
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk").mockImplementationOnce(async () => { await gate.promise; return refused; });
    const { talk } = await chat(source);
    const words = "목차는 그대로 두세요";
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, words);
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));

    await act(async () => navigate({ name: "talk", id: "ag-2" }));
    await act(async () => gate.open());
    await act(async () => navigate({ name: "talk", id: "ag-1" }));
    const back = within(await waitFor(() => screen.getByTestId("agent-talk")));
    await waitFor(() => expect((back.getByRole("textbox", { name: "메시지" }) as HTMLTextAreaElement).value).toBe(words));
    expect(back.getByTestId("talk-target").textContent).toContain("릴리스 노트 정리");
    expect(item).toHaveBeenCalledTimes(1);
    expect(agent).not.toHaveBeenCalled();
  });

  test("a goal send refused after another account signed in does not come back to that account's field", async () => {
    const source = new SyntheticSource({ todoList: true }), gate = openGate();
    const item = vi.spyOn(source, "talk").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status: 401, code: null }; });
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "앞사람의 글");
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    await act(async () => navigate({ name: "talk", id: "ag-2" }));
    clearChats(view.store);
    await act(async () => navigate({ name: "talk", id: "ag-1" }));
    const next = within(view.getByTestId("agent-talk"));
    await quote(next, "릴리스 노트 정리");
    // The app waited for this answer first, so it has acted on it once the test has it too.
    await act(async () => { gate.open(); await item.mock.results[0].value; });
    expect(keptChats(view.store)).toEqual([]);
    expect([field(next).value, next.queryByTestId("talk-target")]).toEqual(["", null]);
  });

  test("a picture alone sent to a goal is the person's line with the picture and the goal's name, not the goal's card", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk");
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    const cards = goalCards(talk, "G1").length;
    await attachPicture(talk);
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(1));
    expect(item.mock.calls[0][0]).toBe("G1");
    expect(item.mock.calls[0][1].parts.map((part) => part.type)).toEqual(["image"]);
    await waitFor(() => expect(attachedToGoal(talk)).toHaveLength(1));
    expect(goalCards(talk, "G1")).toHaveLength(cards);
    expect(agent).not.toHaveBeenCalled();
    view.unmount();

    const again = await openApp("#/talk/ag-1", { source });
    const reread = within(again.getByTestId("agent-talk"));
    await waitFor(() => expect(attachedToGoal(reread)).toHaveLength(1));
  });

  test("a picture alone sent to a goal that did not reach the core shows as unsent, and its resend goes to the same goal under the same id", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const { talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    await attachPicture(talk);
    fireEvent.click(talk.getByRole("button", { name: "보내기" }));
    const line = (await talk.findByTestId("talk-unsent")).closest("[data-testid=talk-mine]") as HTMLElement;
    expect(within(line).getByTestId("talk-sent")).toBeTruthy();
    fireEvent.click(within(line).getByTestId("talk-resend"));
    await waitFor(() => expect(item).toHaveBeenCalledTimes(2));
    expect(item.mock.calls.map(([goal]) => goal)).toEqual(["G1", "G1"]);
    expect(item.mock.calls[1][1].id).toBe(item.mock.calls[0][1].id);
    await waitFor(() => expect(talk.queryByTestId("talk-unsent")).toBeNull());
    await waitFor(() => expect(attachedToGoal(talk)).toHaveLength(1));
    expect(agent).not.toHaveBeenCalled();
  });

  test("the message stays in the chat as the person's line with the goal's name, which opens the goal; the goal's reply stays there", async () => {
    const source = new SyntheticSource({ todoList: true });
    const { view, talk } = await chat(source);
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, "깨지는 변경은 맨 위에 올려 주세요");
    const line = () => talk.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes("깨지는 변경은 맨 위에 올려 주세요"));
    await waitFor(() => expect(line()).toHaveLength(1));
    await waitFor(() => expect(within(line()[0]).getByTestId("talk-to-goal").textContent).toBe("릴리스 노트 정리"));
    view.unmount();

    const again = await openApp("#/talk/ag-1", { source });
    const reread = within(again.getByTestId("agent-talk"));
    await waitFor(() => expect(reread.getAllByTestId("talk-mine").filter((each) => each.textContent?.includes("깨지는 변경은 맨 위에 올려 주세요"))).toHaveLength(1));
    expect(reread.queryAllByTestId("talk-reply").some((each) => each.textContent?.includes("깨지는 변경"))).toBe(false);
    fireEvent.click(reread.getByTestId("talk-to-goal"));
    await waitFor(() => expect(window.location.hash).toBe("#/talk/ag-1/items/G1"));
  });

  test("only an open goal's card in the chat offers the quote: no question, no approval, no finished goal", async () => {
    const source = new SyntheticSource({ todoList: true });
    source.scene.rows.find((row) => row.id === "G4")!.state = "done";
    const { talk } = await chat(source);
    const quotes = await waitFor(() => { const all = talk.getAllByTestId("goal-quote"); expect(all.length).toBeGreaterThan(0); return all; });
    for (const each of quotes) expect(each.closest("[data-item]")?.getAttribute("data-item")).toMatch(/^G/);
    expect(talk.queryByRole("button", { name: quoteOf("온보딩 문서 갱신") })).toBeNull();
    expect(talk.queryByTestId("talk-dock")?.querySelector("[data-testid=goal-quote]") ?? null).toBeNull();
  });
});

test("a goal with no plan keeps one row with its state and no count, and a linked goal the core does not give changes nothing", async () => {
  const drawn = async (followed_by: string[]) => {
    const source = new SyntheticSource({ now: 1_800_000_000 }), goal = source.scene.rows.find((row) => row.id === "G10");
    if (goal?.kind !== "goal") throw new Error("missing goal");
    goal.goal.followed_by = followed_by;
    const view = await openApp("#/threads/ag-3/G10", { source });
    const card = (await view.findByTestId("thread-progress")).closest("ul")!;
    await waitFor(() => { for (const id of followed_by) expect(view.store.status("item", id)).toBe("missing"); expect(view.store.status("automations", "ag-3")).toBe("ok"); });
    const html = card.outerHTML;
    expect([...card.querySelectorAll("strong")].map((title) => title.textContent)).toEqual(["대기"]);
    cleanup();
    return html;
  };
  expect(await drawn(["unreadable"])).toBe(await drawn([]));
});

test("a goal's to-do rows say an approval in the core's words and never call it a question, and a coded question shows no code", async () => {
  const row = async (edit: (todo: TodoItem) => void, refused?: "not_owner_device" | "no_answer") => {
    const source = new SyntheticSource({ now: 1_800_000_000 }), todo = source.scene.rows.find((each) => each.id === "T2");
    if (todo?.kind !== "todo") throw new Error("missing to-do");
    edit(todo);
    // The synthetic core judges every card again on each read, so the refusal is set where it decides.
    if (refused) (source as unknown as { refusal: () => string }).refusal = () => refused;
    const view = await openApp("#/threads/ag-1/G1", { source });
    const link = (await view.findByTestId("thread-progress")).closest("ul")!.querySelector('a[href="#/items/T2"]')!;
    const text = [link.querySelector("strong")!.textContent, link.querySelector("small")!.textContent];
    cleanup();
    return text;
  };
  const approval = approvalOf("secret-share");
  expect(await row((todo) => Object.assign(todo.todo, { options: ["approve", "reject"], recommend: "", approval }))).toEqual([approval.words.text, "할 일 · 승인 필요"]);
  expect(await row((todo) => Object.assign(todo, { title: "stuck", line: "" }))).toEqual(["릴리스 노트 정리 · 문제 생김", "할 일 · 답을 기다리는 질문"]);
  // A question another device can answer still waits for one; a wait that only a read ends does not (lina#1770, lina#856).
  expect((await row(() => {}, "not_owner_device"))[1]).toBe("할 일 · 답을 기다리는 질문");
  expect((await row((todo) => Object.assign(todo.todo, { options: [], recommend: "" }), "no_answer"))[1]).toBe("할 일");
  expect((await row((todo) => Object.assign(todo.todo, { options: [], recommend: "", approval })))[1]).toBe("할 일");
});

describe("an ordinary chat turn around a message to a goal", () => {
  const line = (key: string, mine: boolean, text: string, id: string, goal?: string): ThreadLine => ({ key, mine, text, at: null, state: "kept", id, ...(goal ? { ref: { kind: "item" as const, id: goal }, toGoal: true as const } : {}) });

  test("a goal message stored between a chat message and its reply leaves that reply to the chat's turn, drawn once", () => {
    const answer = "금요일 오후예요.";
    const turn: Sent = { key: "t1", message: "배포는 언제예요?", bubbles: [{ id: null, text: answer, open: false }], state: "done", id: "m_u1", after: null, prior: null, base: 0, from: 0, at: 100, replyAt: 101, told: false };
    const kept = [line("a", true, "배포는 언제예요?", "m_u1"), line("g", true, "깨지는 변경은 맨 위에 올려 주세요", "m_g1", "G1"), line("b", false, answer, "m_a1")];
    const merged = withTurns(kept, 1, [turn]);
    expect(merged.confirmed).toEqual([turn]);
    expect(merged.lines.map((each: ThreadLine) => each.key)).toEqual(["a", "g", "b"]);
    expect(merged.lines.filter((each: ThreadLine) => each.text === answer)).toHaveLength(1);
  });

  test("a goal send not in the history yet is drawn where it was sent, before a chat message and reply that came after it", () => {
    const sent: GoalSend = { key: "g1", goal: "G1", message: "깨지는 변경은 맨 위에 올려 주세요", attached: NO_ATTACHED, request: { expected_agent: "ag-1", parts: [{ type: "text", text: "깨지는 변경은 맨 위에 올려 주세요" }], after_this: false, id: "00000000-0000-4000-8000-000000000001" }, state: "unsent", at: 150, after: "m_a0" };
    const earlier = [line("a", true, "어디까지 왔어요?", "m_u0"), line("b", false, "정리하는 중이에요.", "m_a0")];
    const local: ThreadLine[] = [{ key: "t1-mine", mine: true, text: "오늘 점심은 뭐예요?", at: 200, state: "done" }, { key: "t1", mine: false, text: "김밥이에요.", at: 201, state: "done" }];
    expect(withGoalSends([...earlier, ...local], [sent]).map((each: ThreadLine) => each.key)).toEqual(["a", "b", "g1", "t1-mine", "t1"]);
    const read = [...earlier, line("c", true, "오늘 점심은 뭐예요?", "m_u1"), line("d", false, "김밥이에요.", "m_a1")];
    expect(withGoalSends(read, [sent]).map((each: ThreadLine) => each.key)).toEqual(["a", "b", "g1", "c", "d"]);
    const before: ThreadLine = { key: "t0-mine", mine: true, text: "먼저 보낸 말", at: 100, state: "sending" };
    expect(withGoalSends([...earlier, before, ...local], [sent]).map((each: ThreadLine) => each.key)).toEqual(["a", "b", "t0-mine", "g1", "t1-mine", "t1"]);
    const acknowledged: ThreadLine = { ...before, id: "m_u1", state: "done" };
    expect(withGoalSends([...earlier, acknowledged, ...local], [sent]).map((each) => each.key)).toEqual(["a", "b", "t0-mine", "g1", "t1-mine", "t1"]);
  });
});

describe("a goal send that did not reach the core, then a chat message", () => {
  test("the goal send stays where it was sent, the chat message and its reply come after it, and the chat's newest line is the reply's", async () => {
    const source = new SyntheticSource({ todoList: true });
    const agent = vi.spyOn(source, "agentTalk"), item = vi.spyOn(source, "talk").mockResolvedValueOnce({ ok: false, status: 0, code: null });
    const { talk } = await chat(source);
    const toGoal = "표지 색은 파랑으로 해 주세요", toAgent = "오늘 점심은 뭐예요?";
    fireEvent.click(await quote(talk, "릴리스 노트 정리"));
    send(talk, toGoal);
    await talk.findByTestId("talk-unsent");
    send(talk, toAgent);
    await waitFor(() => expect(agent).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(talk.getAllByTestId("talk-reply").length).toBeGreaterThan(0));
    const order = () => talk.getAllByTestId("talk-mine").map((each: HTMLElement) => (each.textContent?.includes(toGoal) ? "goal" : each.textContent?.includes(toAgent) ? "agent" : "other")).filter((each: string) => each !== "other");
    await waitFor(() => expect(order()).toEqual(["goal", "agent"]));
    expect(item).toHaveBeenCalledTimes(1);
    const previews = () => Array.from(document.querySelectorAll(".goal-agent [data-testid=talk-preview]"), (each: Element) => each.textContent ?? "");
    await waitFor(() => expect(previews().length).toBeGreaterThan(0));
    await waitFor(() => expect(previews().some((each: string) => each.includes(toGoal))).toBe(false));
  });
});
