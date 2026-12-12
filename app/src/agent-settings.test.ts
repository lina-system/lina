import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "./data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate } from "./test/helpers";
import { navigate } from "./router";
import { readFileSync } from "node:fs";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
});

test("the settings controls use the shared radii", () => {
  const css = readFileSync("src/screens/agent-settings.css", "utf8");
  const radii = Array.from(css.matchAll(/border-[\w-]*radius\s*:\s*([^;}]+)/gi), (match) => match[1].trim());
  expect(radii.length).toBeGreaterThan(0);
  for (const radius of radii) expect(radius).toMatch(/^var\(--r-(ctl|row|box)\)$/);
});

test("an owner sends only changed fields, retains a refused edit, and sees the resulting colour and initial", async () => {
  const source = new SyntheticSource();
  const write = vi.spyOn(source, "patchAgent");
  const app = await openApp("#/talk/ag-2/settings", { source });
  const panel = within(await app.findByTestId("side-panel"));
  await panel.findByText("아직 관계 기록이 없어요.");
  expect(panel.queryByText("취향")).toBeNull();
  expect(Array.from(app.getByTestId("side-panel").querySelectorAll("input"), (input) => input.name)).toEqual(["display_name", "color", "specialty", "model", "reasoning_effort", "timezone"]);
  const name = panel.getByLabelText("이름"), color = panel.getByLabelText("얼굴 색"), save = panel.getByRole("button", { name: "저장" });
  fireEvent.input(name, { target: { value: "Leaf" } });
  fireEvent.input(color, { target: { value: "bad" } });
  fireEvent.click(save);
  expect((await panel.findByRole("alert")).textContent).toBe("color: the color must be # and six hexadecimal digits, as #1a2b3c");
  expect(panel.getByDisplayValue("Leaf")).toBe(name);
  expect(app.getByTestId("agent-talk-name").textContent).not.toBe("Leaf");
  fireEvent.input(color, { target: { value: "#235680" } });
  fireEvent.click(save);
  await waitFor(() => expect(app.getByTestId("agent-talk-name").textContent).toBe("Leaf"));
  expect(write).toHaveBeenLastCalledWith("ag-2", { display_name: "Leaf", color: "#235680" });
  expect(panel.getByText("L").style.getPropertyValue("--dot")).toBe("#235680");
});

test("an agent without an explicit model keeps its saved depth even when the agent card omits it", async () => {
  const source = new SyntheticSource();
  const card = source.scene.agents.agents[2];
  expect(card.model).toBeNull();
  await source.patchAgent(card.id, { reasoning_effort: "high" });
  const write = vi.spyOn(source, "patchAgent");
  const path = `#/talk/${card.id}/settings`;
  const app = await openApp(path, { source });
  const depth = await app.findByLabelText("생각 깊이");
  expect(app.getByDisplayValue("high")).toBe(depth);
  for (const [label, value, expected] of [["역할", "Notes", "high"], ["생각 깊이", "low", "low"], ["생각 깊이", "none", "none"], ["생각 깊이", "medium", "medium"]]) {
    fireEvent.input(app.getByLabelText(label), { target: { value } });
    fireEvent.click(app.getByRole("button", { name: "저장" }));
    await waitFor(() => expect(app.getByLabelText(label).hasAttribute("disabled")).toBe(false));
    expect(app.getByDisplayValue(expected)).toBe(app.getByLabelText("생각 깊이"));
    expect(card.reasoning_effort).toBeNull();
    fireEvent.click(app.getByTestId("side-back"));
    fireEvent.click(await app.findByRole("button", { name: "에이전트 설정" }));
    expect(await app.findByDisplayValue(expected)).toBe(app.getByLabelText("생각 깊이"));
  }
  expect(write.mock.calls[0]).toEqual([card.id, { specialty: "Notes" }]);
  fireEvent.input(app.getByLabelText("생각 깊이"), { target: { value: "" } });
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
  await panel.findByDisplayValue("medium");
  await act(async () => { gate.open(); await gate.promise; });
  expect(panel.getByDisplayValue("medium")).toBe(panel.getByLabelText("생각 깊이"));
  expect(panel.queryByText("취향")).toBeNull();
  expect(write).not.toHaveBeenCalled();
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
