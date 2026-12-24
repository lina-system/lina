import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate } from "./test/helpers";
import { navigate } from "./router";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
});

test("an owner sends only changed fields, retains a refused edit, and sees the resulting colour and initial", async () => {
  const source = new SyntheticSource();
  const write = vi.spyOn(source, "patchAgent");
  const app = await openApp("#/talk/ag-2/settings", { source });
  const panel = within(await app.findByTestId("side-panel"));
  await panel.findByText("아직 관계 기록이 없어요.");
  expect(Array.from(app.getByTestId("side-panel").querySelectorAll<HTMLInputElement | HTMLSelectElement>("input:not([type=radio], [type=color]), select"), (field) => field.name)).toEqual(["display_name", "specialty", "timezone", "reasoning_effort"]);
  const name = panel.getByLabelText("이름"), color = panel.getByLabelText<HTMLInputElement>("다른 색"), save = panel.getByRole("button", { name: "저장" });
  const held = app.getByTestId("agent-talk-name").textContent;
  fireEvent.input(name, { target: { value: " " } });
  fireEvent.input(color, { target: { value: "#235680" } });
  fireEvent.click(save);
  expect((await panel.findByRole("alert")).textContent).toBe("display_name: the name must not be empty");
  expect(color.value).toBe("#235680");
  expect(app.getByTestId("agent-talk-name").textContent).toBe(held);
  fireEvent.input(name, { target: { value: "Leaf" } });
  fireEvent.click(save);
  await waitFor(() => expect(app.getByTestId("agent-talk-name").textContent).toBe("Leaf"));
  expect(write).toHaveBeenLastCalledWith("ag-2", { display_name: "Leaf", color: "#235680" });
  expect(panel.getByText("L").style.getPropertyValue("--dot")).toBe("#235680");
});

test("a role changed elsewhere is named before mine replaces it", async () => {
  const source = new SyntheticSource();
  const app = await openApp("#/talk/ag-2/settings", { source });
  const panel = within(await app.findByTestId("side-panel"));
  const role = await panel.findByLabelText<HTMLInputElement>("역할"), save = () => fireEvent.click(panel.getByRole("button", { name: "저장" }));
  fireEvent.input(role, { target: { value: "Mine" } });
  await act(async () => { await source.patchAgent("ag-2", { specialty: "Theirs" }); });
  await waitFor(() => expect(app.store.get("agents")?.agents.find(({ id }) => id === "ag-2")?.specialty).toBe("Theirs"));
  const write = vi.spyOn(source, "patchAgent");
  save();
  expect((await panel.findByRole("alert")).textContent).toContain("Theirs");
  expect([role.value, write.mock.calls.length]).toEqual(["Mine", 0]);
  save();
  await waitFor(() => expect(write).toHaveBeenCalledExactlyOnceWith("ag-2", { specialty: "Mine" }));
});

test.each([
  ["saved", "anthropic/model-a"], ["unset", null], ["no longer listed", "anthropic/model-retired"],
])("an agent whose model is %s has no field for it, and saving its other fields neither sends nor changes it", async (_, model) => {
  const source = new SyntheticSource(), card = source.scene.agents.agents[1];
  Object.assign(card, { model, reasoning_effort: model && "medium" });
  const app = await openApp(`#/settings/agent/${card.id}`, { source }), write = vi.spyOn(source, "patchAgent");
  const depth = await app.findByLabelText("생각 깊이"), form = depth.closest("form")!;
  expect(form.querySelector("[name=model]")).toBeNull();
  fireEvent.change(depth, { target: { value: "low" } });
  fireEvent.input(app.getByLabelText("역할"), { target: { value: "Notes" } });
  fireEvent.submit(form);
  await waitFor(() => expect(write).toHaveBeenCalledExactlyOnceWith(card.id, { specialty: "Notes", reasoning_effort: "low" }));
  await waitFor(() => expect(form.querySelector("fieldset")!.disabled).toBe(false));
  await act(async () => { await app.store.invalidate([["agents"]]); });
  expect(app.store.get("agents")?.agents.find(({ id }) => id === card.id)).toMatchObject({ specialty: "Notes", model });
  expect(await source.agentSettings(card.id)).toMatchObject({ data: { reasoning_effort: "low" } });
});

test("saving mine over a role changed elsewhere keeps the model the other window's agent has", async () => {
  const source = new SyntheticSource(), app = await openApp("#/settings/agent/ag-2", { source });
  const role = await app.findByLabelText("역할"), form = role.closest("form")!;
  fireEvent.input(role, { target: { value: "Mine" } });
  await act(async () => { await source.patchAgent("ag-2", { specialty: "Theirs", model: "openai/model-c" }); });
  await waitFor(() => expect(app.store.get("agents")?.agents.find(({ id }) => id === "ag-2")?.specialty).toBe("Theirs"));
  const write = vi.spyOn(source, "patchAgent");
  fireEvent.submit(form);
  const named = (await within(form).findByRole("alert")).textContent;
  expect(named).toContain("Theirs");
  expect(named).not.toContain("model-c");
  fireEvent.submit(form);
  await waitFor(() => expect(write).toHaveBeenCalledExactlyOnceWith("ag-2", { specialty: "Mine" }));
  expect(source.scene.agents.agents.find(({ id }) => id === "ag-2")).toMatchObject({ specialty: "Mine", model: "openai/model-c" });
});

test("an agent without an explicit model keeps its saved depth even when the agent card omits it", async () => {
  const source = new SyntheticSource();
  const card = source.scene.agents.agents[2];
  expect(card.model).toBeNull();
  await source.patchAgent(card.id, { reasoning_effort: "high" });
  const write = vi.spyOn(source, "patchAgent");
  const path = `#/talk/${card.id}/settings`;
  const app = await openApp(path, { source });
  const depth = () => within(app.getByTestId("side-panel")).findByLabelText<HTMLSelectElement>("생각 깊이");
  expect((await depth()).value).toBe("high");
  const set = (label: string, value: string) => {
    const field = app.getByLabelText(label);
    if (field instanceof HTMLSelectElement) fireEvent.change(field, { target: { value } });
    else fireEvent.input(field, { target: { value } });
  };
  for (const [label, value, expected] of [["역할", "Notes", "high"], ["생각 깊이", "low", "low"], ["생각 깊이", "none", "none"], ["생각 깊이", "medium", "medium"]]) {
    const sent = write.mock.calls.length;
    set(label, value);
    fireEvent.click(app.getByRole("button", { name: "저장" }));
    await waitFor(() => expect([write.mock.calls.length, app.getByLabelText("생각 깊이").closest("fieldset")?.disabled]).toEqual([sent + 1, false]));
    expect((await depth()).value).toBe(expected);
    expect(card.reasoning_effort).toBeNull();
    fireEvent.click(app.getByTestId("side-back"));
    fireEvent.click(await app.findByRole("button", { name: "에이전트 설정" }));
    expect((await depth()).value).toBe(expected);
  }
  expect(write.mock.calls[0]).toEqual([card.id, { specialty: "Notes" }]);
  set("생각 깊이", "");
  fireEvent.click(app.getByRole("button", { name: "저장" }));
  expect((await app.findByRole("alert")).textContent).toContain("reasoning_effort");
  expect(await source.agentSettings(card.id)).toMatchObject({ data: { reasoning_effort: "medium" } });
});

test("a pending or failed owner read cannot submit, and a late response cannot populate the next agent", async () => {
  const source = new SyntheticSource(), gate = openGate();
  const first = await source.agentSettings("ag-1");
  const write = vi.spyOn(source, "patchAgent");
  vi.spyOn(source, "agentSettings").mockImplementationOnce(async () => { await gate.promise; return first; })
    .mockResolvedValueOnce({ kind: "failed", offline: true, at: 1 });
  const app = await openApp("#/talk/ag-1/settings", { source });
  const panel = within(app.getByTestId("side-panel"));
  await panel.findByText("불러오는 중");
  expect(panel.queryByText("저장")).toBeNull();
  navigate({ name: "talk", id: "ag-2", side: { kind: "agent-settings" } });
  await panel.findByText("설정을 읽지 못함");
  expect(panel.queryByText("저장")).toBeNull();
  fireEvent.click(panel.getByText("다시 시도"));
  expect((await panel.findByLabelText<HTMLSelectElement>("생각 깊이")).value).toBe("medium");
  await act(async () => { gate.open(); await gate.promise; });
  expect(panel.getByLabelText<HTMLSelectElement>("생각 깊이").value).toBe("medium");
  expect(panel.getByText("아직 관계 기록이 없어요.")).toBeTruthy();
  expect(panel.queryByText("요즘 함께 계획을 짜고 있어요.")).toBeNull();
  expect(write).not.toHaveBeenCalled();
});

test("the settings of an agent with tastes show its relationship line and leave the tastes to its page", async () => {
  const app = await openApp("#/talk/ag-1/settings", { source: new SyntheticSource() });
  const panel = within(await app.findByTestId("side-panel"));
  await panel.findByText("요즘 함께 계획을 짜고 있어요.");
  expect(panel.queryByText("취향")).toBeNull();
  expect(panel.queryByText("짧은 목록을 좋아해요.")).toBeNull();
});

test("a device denied access sees no agent settings or summary", async () => {
  const app = await openApp("#/talk/ag-1/settings", { source: new SyntheticSource({ settings: "readonly" }) });
  const panel = within(await app.findByTestId("side-panel"));
  await panel.findByText("설정 접근 권한 없음");
  expect(panel.queryAllByRole("textbox")).toHaveLength(0);
  expect(panel.queryByText("요즘 사이")).toBeNull();
});

test("agent reads and edits share the authenticated path and keep the refusal text", async () => {
  const requests: Request[] = [];
  const source = new HttpSource("web", { token: () => "test", fetch: async (input, init) => {
    requests.push(new Request(new URL(String(input), location.href), init));
    return Response.json({ error: { message: "timezone: unknown" } }, { status: 400 });
  } });
  await source.agentSettings("a b");
  expect(await source.patchAgent("a b", { timezone: "Moon" })).toMatchObject({ ok: false, detail: "timezone: unknown" });
  expect(requests.map((r) => [r.method, new URL(r.url).pathname, r.headers.get("X-Lina-Token")])).toEqual([
    ["GET", "/api/lina/agents/a%20b", "test"], ["PATCH", "/api/lina/agents/a%20b", "test"],
  ]);
  expect(await requests[1].json()).toEqual({ timezone: "Moon" });
});
