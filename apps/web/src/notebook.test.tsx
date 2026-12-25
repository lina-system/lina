import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate } from "./test/helpers";

afterEach(() => { cleanup(); localStorage.clear(); });

async function notebook(source = new SyntheticSource(), agent = "ag-1") {
  const app = await openApp(`#/talk/${agent}/me`, { source });
  const panel = within(await app.findByTestId("side-panel"));
  fireEvent.click(await panel.findByRole("button", { name: "실험 노트" }));
  return { app, panel };
}

test("the list opens chronological evidence and returns to the same agent's ideas", async () => {
  const { panel } = await notebook();
  const list = within(await panel.findByRole("list", { name: "실험 노트" }));
  for (const label of ["유지", "버림", "진행 중"]) expect(list.getByText(label)).toBeTruthy();
  expect(panel.getByText("3개 · 진행 중 1 · 유지 1 · 버림 1")).toBeTruthy();
  fireEvent.click(list.getByText("이미지 크기 줄이기"));
  await panel.findByText("첫 화면 2초 이내");
  expect(panel.getByRole("heading", { name: "이미지 크기 줄이기" })).toBeTruthy();
  const tries = within(panel.getByRole("list", { name: "시도" })).getAllByRole("listitem");
  expect(tries.map(row => row.textContent)).toEqual([expect.stringContaining("첫 화면 3초"), expect.stringContaining("첫 화면 2초")]);
  expect(tries[1].textContent).toContain("새 압축 방식 지원");
  expect(tries[1].textContent).toContain("두 번째 측정");
  fireEvent.click(panel.getByTestId("side-back"));
  await panel.findByText("이미지 크기 줄이기");
});

test.each([["주간 묶음 발송", "다시 열기", "다시 열어 줘"], ["목차 자동 생성", "버리기", "버려 줘"]])("%s prepares an editable request without sending", async (idea, action, verb) => {
  const source = new SyntheticSource();
  const send = vi.spyOn(source, "agentTalk");
  const app = await openApp("#/talk/ag-1", { source });
  const field = await app.findByRole("textbox", { name: "메시지" });
  fireEvent.input(field, { target: { value: "Draft" } });
  fireEvent.click(app.getByTestId("talk-panel"));
  const panel = within(await app.findByTestId("side-panel"));
  fireEvent.click(await panel.findByText("실험 노트"));
  fireEvent.click(await panel.findByText(idea));
  const button = await panel.findByRole("button", { name: action });
  const id = location.hash.split("/").at(-1);
  expect(id).toMatch(/^[a-f0-9-]{36}$/);
  fireEvent.click(button);
  await app.findByDisplayValue(`실험 노트에서 이 항목을 ${verb}. (${id})`);
  await waitFor(() => expect(app.queryByTestId("side-panel")).toBeNull());
  fireEvent.click(app.getByRole("button", { name: "취소" }));
  await app.findByDisplayValue("Draft");
  expect(send).not.toHaveBeenCalled();
});

async function goalDraft(source: SyntheticSource) {
  const app = await openApp("#/talk/ag-1", { source });
  const chat = within(app.getByTestId("agent-talk"));
  fireEvent.click(await chat.findByRole("button", { name: "릴리스 노트 정리 인용" }));
  fireEvent.input(chat.getByRole("textbox", { name: "메시지" }), { target: { value: "Draft" } });
  const prepare = async () => {
    fireEvent.click(app.getByTestId("talk-panel"));
    const panel = within(await app.findByTestId("side-panel"));
    fireEvent.click(await panel.findByText("실험 노트"));
    fireEvent.click(await panel.findByText("목차 자동 생성"));
    fireEvent.click(await panel.findByRole("button", { name: "버리기" }));
    await chat.findByDisplayValue(/버려 줘/);
  };
  return { chat, prepare };
}

test("canceling a notebook request sends the restored draft to its original goal", async () => {
  const source = new SyntheticSource({ todoList: true });
  const goal = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
  const { chat, prepare } = await goalDraft(source);
  expect(chat.getByTestId("talk-target").textContent).toContain("릴리스 노트 정리");
  await prepare();
  expect(chat.queryByTestId("talk-target")).toBeNull();
  fireEvent.click(await chat.findByRole("button", { name: "취소" }));
  await chat.findByDisplayValue("Draft");
  fireEvent.click(chat.getByRole("button", { name: "보내기" }));
  expect(agent).not.toHaveBeenCalled();
  await waitFor(() => expect(goal).toHaveBeenCalledWith("G1", expect.objectContaining({ parts: [{ type: "text", text: "Draft" }] })));
});

test("a Desk read completed during a notebook request stays with the restored goal draft", async () => {
  const source = new SyntheticSource({ todoList: true }), gate = openGate();
  const goal = vi.spyOn(source, "talk"), agent = vi.spyOn(source, "agentTalk");
  const version = "a".repeat(40);
  vi.spyOn(source, "deskAccess").mockImplementation(async () => {
    await gate.promise;
    return { ok: true, file: "first", agents: [] };
  });
  const read = vi.spyOn(source, "deskFile").mockResolvedValue({ ok: true, kind: "bytes", size: 4, blob: new Blob(["news"]), etag: `"${version}"` });
  const { chat, prepare } = await goalDraft(source);
  const picker = await chat.findByLabelText("데스크 출처 선택");
  const name = within(picker).getAllByRole("option")[1].textContent ?? "";
  fireEvent.change(picker, { target: { value: name } });
  await chat.findByText(/출처 확인 중/);
  await prepare();
  await act(async () => { gate.open(); await gate.promise; });
  expect(chat.queryByTestId("talk-target")).toBeNull();
  fireEvent.click(await chat.findByRole("button", { name: "취소" }));
  await chat.findByDisplayValue("Draft");
  await chat.findByText(`${name} ×`);
  expect(read).toHaveBeenCalledTimes(1);
  fireEvent.click(chat.getByRole("button", { name: "보내기" }));
  const [repo, ...parts] = name.split("/");
  expect(goal).toHaveBeenCalledWith("G1", expect.objectContaining({
    parts: [{ type: "text", text: "Draft" }],
    goal_source: { goal: "G1", file: { repo, path: parts.join("/") }, identity: "first", version },
  }));
  expect(agent).not.toHaveBeenCalled();
});

test("an agent with no entries sees an empty notebook", async () => {
  const { panel } = await notebook(new SyntheticSource(), "ag-2");
  await panel.findByText("기록 없음");
});

test.each([[401, "실험 노트 접근 권한 없음"], [403, "실험 노트 접근 권한 없음"], [404, "찾을 수 없음"], [500, "실험 노트를 읽지 못함"], [0, "연결 끊김"]] as const)("read failure %i is distinct from an empty list", async (status, label) => {
  const requests: Request[] = [];
  const http = new HttpSource("web", { token: () => "test", fetch: async (url, init) => {
    requests.push(new Request(new URL(String(url), location.href), init));
    if (!status) throw new TypeError();
    return new Response(null, { status });
  } });
  const source = new SyntheticSource();
  vi.spyOn(source, "notebook").mockImplementationOnce(agent => http.notebook(agent));
  const app = await openApp("#/talk/ag-1/notebook", { source }), panel = within(await app.findByTestId("side-panel"));
  await panel.findByText(label);
  expect(new URL(requests[0].url).pathname).toBe("/api/lina/agents/ag-1/notebook");
  expect(requests[0].headers.get("X-Lina-Token")).toBe("test");
  fireEvent.click(panel.getByText("다시 시도"));
  await panel.findByText("목차 자동 생성");
});

test("a missing detail never exposes another agent's evidence or actions", async () => {
  const source = new SyntheticSource();
  const requests: string[] = [];
  const http = new HttpSource("web", { token: () => "test", fetch: async url => {
    requests.push(String(url));
    return new Response(null, { status: 404 });
  } });
  vi.spyOn(source, "notebookEntry").mockImplementationOnce((agent, id) => http.notebookEntry(agent, id));
  const { panel } = await notebook(source);
  fireEvent.click(await panel.findByText("이미지 크기 줄이기"));
  await panel.findByText("찾을 수 없음");
  expect(requests).toEqual(["/api/lina/agents/ag-1/notebook/00000000-0000-4000-8000-000000000001"]);
  expect(panel.queryByText("버리기")).toBeNull();
  expect((await source.notebookEntry("ag-2", "00000000-0000-4000-8000-000000000001")).kind).toBe("missing");
});
