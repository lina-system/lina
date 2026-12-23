import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { ReadResult } from "../../client/src/data/source";
import type { SettingsView } from "../../client/src/api/client";
import type { Store } from "../../client/src/data/store";
import { appliedModels, changedValues, ruleLabel } from "../../client/src/model/settings";
import { findPlaces, settingPlaces } from "../../client/src/model/settings-places";
import { SETTINGS_WORD as S } from "../../client/src/settings-words";
import { AUTOMATION, SCENARIO_WORD, W } from "../../client/src/words";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { currentSettings } from "./data/synthetic-settings";
import { openApp } from "./test/helpers";
import { SettingsEdits } from "./ui/settings-edits";

const makeSrc = (settings: SettingsScript | null = null) => new SyntheticSource({ now: Math.floor(Date.now() / 1000), settings });

const open = async (hash: string, source = makeSrc(), wide = true) => {
  const view = await openApp(hash, { source, wide });
  await view.findByTestId("settings-menu");
  return view;
};
type View = Awaited<ReturnType<typeof open>>;
const field = (view: View) => view.getByTestId("settings-search") as HTMLInputElement;
const search = (view: View, query: string) => fireEvent.input(field(view), { target: { value: query } });
const links = (view: View) => view.queryAllByTestId("settings-result").map((row) => row.querySelector("a")!);
const applied = (view: View) => view.source.settingsWrites.filter(({ status }) => status < 300).length;
const failReads = (source: SyntheticSource, name: string, result: Extract<ReadResult<never>, { kind: "failed" }>) => {
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation(((route: Parameters<typeof read>[0], id?: string) => (route === name ? Promise.resolve(result) : read(route, id))) as typeof source.read);
};

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
});

describe("finding a setting", () => {
  const scene = makeSrc().scene;
  const scenario = { id: "s1", name: "청구서 정리", inputs: ["메일"] } as unknown as Parameters<typeof settingPlaces>[0]["scenarios"][number];
  const input = { settings: currentSettings(scene.settings), agents: scene.agents.agents, connections: [{ name: "모래 달력" }] as never, devices: undefined, scenarios: [scenario] };

  test.each([
    ["커넥터", "setting:connections"], ["MCP", "setting:connections"], ["연결", "setting:connections"],
    ["매일", "talk"], ["반복", "talk"], ["schedule", "talk"], ["시나리오", "scenarios"], ["example", "scenarios"],
  ])("%s leads to its own place", (query, place) => {
    const [first] = findPlaces(settingPlaces(input), query);
    expect(first.to.name === "setting" ? `setting:${first.to.page}` : first.to.name).toBe(place);
  });

  test("only what the core returned is found, and a found schedule belongs to its agent", () => {
    const names = (agents: typeof input.agents, connections: typeof input.connections) => settingPlaces({ ...input, agents, connections, scenarios: [] }).map(({ title }) => title);
    expect(names(input.agents, input.connections)).toEqual(expect.arrayContaining([input.agents[0].name, "모래 달력", AUTOMATION.title]));
    const none = names([], [] as never);
    for (const absent of [input.agents[0].name, "모래 달력", AUTOMATION.title, SCENARIO_WORD.title]) expect(none).not.toContain(absent);
    expect(findPlaces(settingPlaces(input), "매일").map(({ path }) => path)).toEqual(input.agents.map((agent) => [W.agents, agent.name]));
  });

  test("a result shows its path and scope, opens by keyboard, and Back returns to the same results and row", async () => {
    const view = await open("#/settings");
    search(view, "커넥터");
    expect(links(view)[0].textContent).toContain(`${W.settings} · ${S.scope.account}`);
    field(view).focus();
    fireEvent.keyDown(field(view), { key: "ArrowDown" });
    expect(document.activeElement).toBe(links(view)[0]);
    const chosen = links(view)[0].getAttribute("href");
    fireEvent.click(links(view)[0]);
    await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe("connections"));
    expect(field(view).value).toBe("커넥터");
    await act(async () => { window.history.back(); });
    await view.findByTestId("screen-settings");
    expect([field(view).value, document.activeElement?.getAttribute("href")]).toEqual(["커넥터", chosen]);
  });

  test.each([true, false])("of two results with one address only the opened one is marked and focused again (wide %s)", async (wide) => {
    const view = await open("#/settings", makeSrc(), wide);
    search(view, W.models);
    const twins = () => links(view).filter((link) => link.getAttribute("href") === "#/settings/models");
    expect(twins()).toHaveLength(2);
    const chosen = twins()[1].textContent;
    fireEvent.click(twins()[1]);
    await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe("models"));
    if (wide) expect(twins().map((link) => link.getAttribute("aria-current"))).toEqual([null, "page"]);
    if (wide) return;
    await act(async () => { window.history.back(); });
    await waitFor(() => expect(document.activeElement?.textContent).toBe(chosen));
  });

  test("Escape clears the search alone, and the open page's item is current again", async () => {
    const view = await open("#/settings/models");
    search(view, "알림");
    expect(links(view).length).toBeGreaterThan(0);
    fireEvent.keyDown(field(view), { key: "Escape" });
    expect([field(view).value, document.activeElement, view.getByTestId("setting-page").dataset.page]).toEqual(["", field(view), "models"]);
    expect(view.getByTestId("menu-models").querySelector("[aria-current=page]")).not.toBeNull();
  });

  test("no result, a failed read and denied access read differently", async () => {
    const none = await open("#/settings");
    search(none, "없는설정이름");
    await waitFor(() => expect(none.getByTestId("settings-none").textContent).toBe(W.searchNone));
    none.unmount();

    const source = makeSrc();
    failReads(source, "connections", { kind: "failed", offline: false, at: 1 });
    const failed = await open("#/settings", source);
    search(failed, "없는설정이름");
    await waitFor(() => expect(failed.getByTestId("settings-unread").textContent).toContain("읽기 실패"));
    expect(failed.queryByTestId("settings-none")).toBeNull();
    failed.unmount();

    const denied = await open("#/settings");
    search(denied, "알림");
    failReads(denied.source, "connections", { kind: "failed", offline: false, at: 1, denied: true });
    await act(async () => { await denied.store.invalidate([["connections"]]); });
    await waitFor(() => expect(denied.getByTestId("settings-denied").textContent).toBe(W.agentDenied));
    expect(links(denied)).toEqual([]);
  });
});

describe("what a setting is, where it was set and what it covers", () => {
  test("a goal choice overrides the agent's own model for goals alone", () => {
    const { settings, agents } = makeSrc().scene, agent = { ...agents.agents[0], model: "anthropic/model-a", reasoning_effort: null };
    const uses = { goal: { model: "anthropic/model-b", reasoning_effort: null } } as unknown as Parameters<typeof appliedModels>[1];
    const read = (each: typeof uses) => appliedModels(agent, each, currentSettings(settings), settings.models).map(({ use, value, source }) => [use, value.includes("model-b"), source]);
    expect(read(uses)).toEqual([["talk", false, "agent"], ["goal", true, "uses"]]);
    expect(read(undefined)).toEqual([["talk", false, "agent"], ["goal", false, "agent"]]);
  });

  test("the menu lists the devices while one is open, each named with its state", async () => {
    const view = await open("#/settings/models");
    expect(view.queryByRole("list", { name: S.deviceList })).toBeNull();
    view.unmount();
    const device = await open("#/settings/device/" + encodeURIComponent("모래톱")), list = within(device.getByRole("list", { name: S.deviceList }));
    expect(list.getAllByRole("link").map((link) => link.getAttribute("aria-label"))).toContain(`물레방아 · ${W.offline} · ${W.toolFailing("글결")}`);
  });

  test("the menu's own Back leads to Me, and only a nested page has one of its own", async () => {
    const view = await open("#/settings/models");
    expect(view.queryByTestId("back")).toBeNull();
    fireEvent.click(view.getByTestId("settings-back"));
    await view.findByTestId("screen-me");
    view.unmount();
    expect((await open("#/settings/fallback")).getByTestId("back")).toBeTruthy();
  });

  test("a runner whose model is used up offers the first model with something left", async () => {
    const view = await open("#/settings/runner/codex/model");
    fireEvent.click(within(await view.findByTestId("runner-spent")).getByRole("button", { name: S.changeTo("model-a") }));
    await waitFor(() => expect(view.queryByTestId("runner-spent")).toBeNull());
    expect(applied(view)).toBe(1);
  });

  test("a node that needs a sign-in asks for it from the nodes page", async () => {
    const source = makeSrc(), ask = vi.spyOn(source, "signInDevice"), view = await open("#/nodes", source);
    fireEvent.click(await view.findByRole("button", { name: S.signIn("탐색") }));
    await waitFor(() => expect(ask).toHaveBeenCalledExactlyOnceWith("솔방울", "탐색"));
  });
});

describe("a change another window beat to the save", () => {
  const lose = async () => {
    const view = await open("#/settings/devices", makeSrc("stale"));
    fireEvent.click(view.getByRole("switch", { name: "모래톱 켜기" }));
    const notice = await view.findByTestId("settings-conflict");
    return { view, notice, on: () => view.getByRole("switch", { name: "모래톱 켜기" }).getAttribute("aria-checked") };
  };

  test("stays beside the saved value and applies only when saved again", async () => {
    const { view, notice, on } = await lose();
    expect(notice.textContent).toContain("모래톱");
    expect([on(), applied(view)]).toEqual(["true", 0]);
    fireEvent.click(view.getByTestId("conflict-save"));
    await waitFor(() => expect(applied(view)).toBe(1));
    await waitFor(() => expect([on(), view.queryByTestId("settings-conflict")]).toEqual(["false", null]));
  });

  test("taking the saved value writes nothing", async () => {
    const { view, on } = await lose();
    fireEvent.click(view.getByTestId("conflict-drop"));
    await waitFor(() => expect(view.queryByTestId("settings-conflict")).toBeNull());
    expect([on(), applied(view)]).toEqual(["true", 0]);
  });
});

test("a device opened from the nodes table is marked in the menu's unfolded list", async () => {
  const view = await open("#/nodes");
  fireEvent.click((await view.findAllByTestId("node-row"))[0].querySelector("a")!);
  await view.findByTestId("device-page");
  expect(view.getByTestId("settings-menu").querySelector("[aria-current=page]")?.textContent).toContain("모래톱");
});

test("a change cannot be undone while the history is unread", async () => {
  const source = makeSrc();
  failReads(source, "settingsHistory", { kind: "failed", offline: false, at: 1 });
  const view = await open("#/settings/history", source);
  await within(view.getByTestId("setting-page")).findByText(/읽기 실패/);
  expect((view.getByTestId("rollback") as HTMLButtonElement).disabled).toBe(true);
});

test("a lost change that already equals the saved value does not come back later", async () => {
  const node = (off: boolean) => ({ devices: { nodes: { a: off ? { off: true } : {} } } });
  const at = (id: string, off: boolean) => ({ writable: true, revision: { id }, settings: node(off) }) as unknown as SettingsView;
  let view = at("r1", false);
  const store = {
    get: () => view,
    write: async () => ({ ok: false, status: 412, detail: null }),
    invalidate: async () => { view = at("r2", true); },
  } as unknown as Store;
  const note = vi.fn(), edits = new SettingsEdits(store, { note }, () => {});
  edits.change("device:a:off", node(true));
  await waitFor(() => expect(note).toHaveBeenCalledOnce());
  expect(edits.held).toBeNull();
  view = at("r3", false);
  expect(edits.held).toBeNull();
});

test("the notification switch reads as words in the history", () => {
  const { settings } = makeSrc().scene;
  expect(changedValues([{ path: "notifications.enabled", from: null, to: false }], currentSettings(settings), settings.models)).toEqual([{ label: W.bell, from: W.switchOn, to: W.switchOff }]);
});

test("an offline device says that it takes no new work, on the list and on its own page", async () => {
  const list = await open("#/settings/devices");
  expect((await list.findByTestId("devices-offline")).textContent).toContain("새 작업을 받지 못함");
  list.unmount();
  const device = await open("#/settings/device/" + encodeURIComponent("물레방아"));
  expect((await device.findByTestId("device-offline")).textContent).toContain("새 작업을 받지 못함");
});

test("undoing an added rule is asked about as removing it", async () => {
  const view = await open("#/settings/history");
  await waitFor(() => expect((view.getByTestId("rollback") as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(view.getByTestId("rollback"));
  const question = await view.findByTestId("rollback-question");
  expect(question.textContent).toContain(W.remove(W.rule("급함 · S")));
  expect(question.textContent).not.toContain(W.added(W.rule("급함 · S")));
});

test.each(["added device", "removed device", "removed rule"])("undoing: %s is asked about as what the undo does", async (kind) => {
  const source = makeSrc(), name = "새노드";
  const rules = currentSettings(source.scene.settings).worker!.routing!, rule = W.rule(ruleLabel(rules[0]));
  const save = (patch: Parameters<typeof source.settingsPatchedElsewhere>[0]) => expect(source.settingsPatchedElsewhere(patch)).toMatchObject({ ok: true });
  if (kind === "removed rule") save({ worker: { routing: rules.slice(1) } });
  else save({ devices: { nodes: { [name]: { host: "node-a" } } } });
  if (kind === "removed device") save({ devices: { nodes: { [name]: null } } });
  const view = await open("#/settings/history", source);
  await waitFor(() => expect((view.getByTestId("rollback") as HTMLButtonElement).disabled).toBe(false));
  fireEvent.click(view.getByTestId("rollback"));
  const asked = (await view.findByTestId("rollback-question")).textContent;
  expect(asked).toContain(kind === "added device" ? W.remove(name) : W.added(kind === "removed device" ? name : rule));
});

test("on a phone an offline device says so before its settings", async () => {
  const view = await openApp("#/settings/device/" + encodeURIComponent("물레방아"), { source: makeSrc(), wide: false });
  const notice = await view.findByTestId("device-offline"), settings = view.getByRole("list", { name: W.assignment });
  expect(notice.compareDocumentPosition(settings) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
});

test("a read-only device sees a lock on each page it can change nothing on, and cannot start a sign-in or add a node", async () => {
  const view = await open("#/settings", makeSrc("readonly"));
  await view.findByTestId("read-only");
  const locked = ["alerts", "agents", "models", "usage", "connections", "devices", "history", "advanced"].filter((page) => view.getByTestId(`index-${page}`).classList.contains("is-read-only"));
  expect(locked).toEqual(["agents", "models", "connections", "devices", "history", "advanced"]);
  view.unmount();
  const connections = await open("#/settings/connections", makeSrc("readonly"));
  expect(((await connections.findByLabelText(W.mcpRoute)) as HTMLInputElement).matches(":disabled")).toBe(true);
  connections.unmount();
  const nodes = await open("#/nodes", makeSrc("readonly"));
  expect(((await nodes.findByTestId("node-join")) as HTMLButtonElement).disabled).toBe(true);
});

test.each([
  [500, null, false],
  [403, "worker.default_runner: not allowed", false],
  [422, "worker.runners.claude.model: is unknown", false],
  [422, "worker.default_runner: runner 'claude' is off", true],
] as const)("a failed switch-off with %s %s blames the default model only when the core does", async (status, detail, blamed) => {
  const source = makeSrc();
  vi.spyOn(source, "patchSettings").mockResolvedValue({ ok: false, status, detail });
  const view = await open("#/settings/runner/claude", source);
  fireEvent.click(await view.findByRole("switch", { name: "model-a 켜기" }));
  await waitFor(() => expect(view.getByTestId("setting-page").textContent).toContain(detail ?? W.writeFailed));
  expect(view.queryByTestId("runner-refused") !== null).toBe(blamed);
});

test("a failed device read is named instead of counting no device as offline", async () => {
  const source = makeSrc();
  failReads(source, "devices", { kind: "failed", offline: false, at: 1 });
  const view = await open("#/settings/devices", source);
  await waitFor(() => expect(view.getByTestId("devices-summary").textContent).toContain("읽기 실패"));
  expect(view.getByTestId("devices-summary").textContent).not.toContain(W.offline);
});

test("a device that does not exist keeps its list marked in the menu", async () => {
  const view = await openApp("#/settings/device/machine-a");
  await view.findByTestId("device-missing");
  expect(view.getByTestId("menu-devices").querySelector("[aria-current=page]")?.textContent).toBe(W.machine);
});
