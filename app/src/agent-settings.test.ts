import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "./data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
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
