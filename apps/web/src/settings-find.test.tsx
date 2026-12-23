import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { ReadResult } from "../../client/src/data/source";
import type { Settings, SettingsChange, SettingsModel, SettingsView } from "../../client/src/api/client";
import { Store } from "../../client/src/data/store";
import { changedValues, changesLine, diffFields, mergePatch, parseModel, ruleLabel, runnerName, runnerTable, undoValues } from "../../client/src/model/settings";
import { findPlaces, settingPlaces } from "../../client/src/model/settings-places";
import { SETTINGS_WORD as S } from "../../client/src/settings-words";
import { AUTOMATION, SCENARIO_WORD, W } from "../../client/src/words";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { currentSettings } from "./data/synthetic-settings";
import { App } from "./app";
import { navigate } from "./router";
import { openApp, openGate, setWide } from "./test/helpers";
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
  sessionStorage.clear();
});

describe("finding a setting", () => {
  const scene = makeSrc().scene;
  const scenario = { id: "s1", name: "청구서 정리", inputs: ["메일"] } as unknown as Parameters<typeof settingPlaces>[0]["scenarios"][number];
  const input = { settings: currentSettings(scene.settings), agents: scene.agents.agents, connections: [{ name: "모래 달력" }] as never, devices: undefined, scenarios: [scenario] };

  test.each([
    ["구독 계정", "setting:accounts"], ["구독", "setting:accounts"], ["계정", "setting:accounts"], ["한도", "setting:accounts"], ["남은 양", "setting:accounts"],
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
    search(view, "규칙");
    const twins = () => links(view).filter((link) => link.getAttribute("href") === "#/settings/advanced");
    expect(twins()).toHaveLength(2);
    const chosen = twins()[1].textContent;
    fireEvent.click(twins()[1]);
    await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe("advanced"));
    if (wide) expect(twins().map((link) => link.getAttribute("aria-current"))).toEqual([null, "page"]);
    if (wide) return;
    await act(async () => { window.history.back(); });
    await waitFor(() => expect(document.activeElement?.textContent).toBe(chosen));
  });

  test("Escape clears the search alone, and the open page's item is current again", async () => {
    const view = await open("#/settings/usage");
    search(view, "알림");
    expect(links(view).length).toBeGreaterThan(0);
    fireEvent.keyDown(field(view), { key: "Escape" });
    expect([field(view).value, document.activeElement, view.getByTestId("setting-page").dataset.page]).toEqual(["", field(view), "usage"]);
    expect(view.getByTestId("menu-usage").querySelector("[aria-current=page]")).not.toBeNull();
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

describe("the models are fixed on the service side", () => {
  const scene = makeSrc().scene;

  test.each(["모델", "용도별 모델", "용도별", "대체 모델", "쿼터", "예비", "ai", "두뇌", "model", "하위 에이전트", "생각 깊이", "목표"])("%s finds no entry of the removed page", (query) => {
    const places = settingPlaces({ settings: currentSettings(scene.settings), agents: scene.agents.agents, connections: [], devices: undefined, scenarios: [] });
    const found = findPlaces(places, query);
    expect(found.filter(({ title, path }) => [title, ...path].some((word) => ["모델", "용도별 모델", "대체 모델"].includes(word)))).toEqual([]);
    expect(found.filter(({ to }) => to.name === "setting" && /^(models|fallback)|\/(model|fallback)$/.test(to.page))).toEqual([]);
  });

  test("a name only the removed page had finds nothing", async () => {
    const view = await open("#/settings");
    search(view, "용도별 모델");
    await waitFor(() => expect(view.getByTestId("settings-none").textContent).toBe(W.searchNone));
  });

  test.each(["agents", "agent/ag-1"])("%s names no model of an agent", async (page) => {
    const source = makeSrc(), view = await open(`#/settings/${page}`, source);
    await waitFor(() => expect(view.getByTestId("setting-page").textContent).toContain(W.effort));
    await waitFor(() => expect(view.store.status("settingsModels")).toBe("ok"));
    const shown = view.getByTestId("setting-page"), text = [shown.textContent, ...Array.from(shown.querySelectorAll("input, option"), (each) => (each as HTMLInputElement).value)].join(" ");
    expect(source.scene.settings.models.map(({ id }) => id).filter((id) => text.includes(id))).toEqual([]);
    expect(text).not.toContain("모델");
  });

  test.each([[null, W.connected], ["models-down", W.readFailed()]] as const)("the connections page reads the gateway's status (%s)", async (script, word) => {
    const view = await open("#/settings/connections", makeSrc(script));
    await waitFor(() => expect(view.getByTestId("model-gateway").textContent).toContain(word));
  });

  test("the connections page reads the gateway as connecting until its first answer", async () => {
    const source = makeSrc(), read = source.read.bind(source), gate = openGate();
    vi.spyOn(source, "read").mockImplementation((async (route: Parameters<typeof read>[0], id?: string) => { if (route === "settingsModels") await gate.promise; return read(route, id); }) as typeof source.read);
    const view = await open("#/settings/connections", source);
    expect(view.getByTestId("model-gateway").textContent).toContain(W.connecting);
    await act(async () => { gate.open(); });
    await waitFor(() => expect(view.getByTestId("model-gateway").textContent).toContain(W.connected));
  });

  const modelsOf = (settings: Settings) => ({
    uses: settings.model_uses, defaults: settings.worker?.models,
    runners: Object.entries(settings.worker?.runners ?? {}).filter(([, { model, fallback_model }]) => model || fallback_model).map(([name, { model, fallback_model }]) => [name, parseModel(model, settings)?.provider, parseModel(model, settings)?.id, fallback_model]),
  });

  // What a control is called: its own words, its label, its accessible name, title, placeholder and field name.
  const called = (each: HTMLElement) => [each.textContent, each.closest("label")?.textContent, ...["aria-label", "title", "placeholder", "name"].map((name) => each.getAttribute(name))].filter(Boolean).join(" ");
  const addsModel = () => [...document.querySelectorAll<HTMLElement>("a, button, input, select, textarea, [role=button], [role=link], [role=radio], [role=switch]")]
    .filter((each) => (each as HTMLInputElement).type === "url" || /모델|주소|엔드포인트|model|address|endpoint|\burl\b/i.test(called(each))).map(called);

  test.each([true, false])("no control of any settings page chooses or adds a model or takes its address (wide %s)", async (wide) => {
    const change = vi.spyOn(SettingsEdits.prototype, "change"), pages = ["#/settings", "#/nodes"], ids = scene.settings.models.flatMap(({ provider, id }) => [id, `${provider}/${id}`]);
    for (const hash of pages) {
      const source = makeSrc(), view = await openApp(hash, { source, wide }), start = currentSettings(source.scene.settings), before = modelsOf(start);
      await waitFor(() => expect(["settings", "settingsModels", "agents", "devices"].map((name) => view.store.status(name as "agents"))).toEqual(["ok", "ok", "ok", "ok"]));
      if (hash.includes("/agent/")) await view.findByLabelText(W.effort);
      for (const link of view.container.querySelectorAll("a")) { const to = link.getAttribute("href")!; if (/^#\/(settings|nodes)/.test(to) && !pages.includes(to)) pages.push(to); }
      expect(addsModel(), hash).toEqual([]);
      // Only the page's own controls: one of the frame around it would lead away before the rest are used. Its choices go before its plain buttons for the same reason.
      const own = view.container.querySelector(wide ? ".settings-body" : ".phone-main")!, places = [own, ...view.container.querySelectorAll(".settings-header-end")], all = (selector: string) => places.flatMap((each) => [...each.querySelectorAll<HTMLElement>(selector)]), choices = all("input, select, textarea, [role=radio], [role=switch]");
      const controls = [...choices, ...all("button").filter((each) => !choices.includes(each))];
      expect(controls.filter((each) => (each as HTMLInputElement).name === "model" || /^(모델|대체 모델)$/.test(each.closest("label")?.firstChild?.textContent ?? each.getAttribute("aria-label") ?? "")), hash).toEqual([]);
      expect(own.outerHTML.match(/[^<>]*model-[a-d]\b[^<>]*/g), `${hash} names a model`).toBeNull();
      expect([...own.querySelectorAll("option")].map(({ value }) => value).filter((value) => ids.includes(value)), hash).toEqual([]);
      for (const control of controls) {
        if (!control.isConnected) continue;
        if (control instanceof HTMLSelectElement) for (const { value } of [...control.options]) fireEvent.change(control, { target: { value } });
        else if (control.matches("button:not([type=submit])")) fireEvent.click(control);
        expect(addsModel(), `${hash}, after ${called(control)}`).toEqual([]);
      }
      for (const [, patch] of change.mock.calls) expect(modelsOf(mergePatch(start, typeof patch === "function" ? patch(start) : patch)), hash).toEqual(before);
      change.mockClear();
      await act(async () => view.unmount());
    }
    expect(pages).toEqual(expect.arrayContaining(["agents", "agent/ag-1", "accounts", "usage", "connections", "devices", "history", "advanced", "default-runner", "runner/claude", "runner/claude/effort", "runner/codex/effort"].map((page) => `#/settings/${page}`)));
  }, 30_000);

  test.each([true, false])("the settings search offers no way to add a model or enter its address (wide %s)", async (wide) => {
    const view = await open("#/settings", makeSrc(), wide);
    for (const query of ["모델 추가", "모델 주소", "내 모델", "로컬 모델", "엔드포인트", "주소", "add model", "model url", "endpoint", "ollama", "localhost"]) {
      search(view, "커넥터");
      await waitFor(() => expect(links(view).length).toBeGreaterThan(0));
      search(view, query);
      await waitFor(() => expect(view.getByTestId("settings-none").textContent).toBe(W.searchNone));
      expect(links(view)).toEqual([]);
    }
  });

  describe("a runner is named by its tool", () => {
    const runners = (table: NonNullable<Settings["worker"]>["runners"]): Settings => ({ worker: { runners: table } });
    const namesIn = (settings: Settings) => runnerTable(settings).map(([key]) => runnerName(key, settings));

    test("by what the core says it runs, and by its key where that is no tool the app knows", () => {
      expect(namesIn(runners({ claude: { type: "claude", model: "anthropic/model-a" }, codex: { type: "command", argv: ["/opt/bin/codex", "exec", "-"] }, dsh: { type: "command", argv: ["dsh", "-"] }, night: { type: "claude-next" }, cursor: { type: "command" } })))
        .toEqual(["LINA", "Claude Code", "Codex", "dsh", "night", "Cursor"]);
    });

    test.each([
      ["two of one tool", { claude: { type: "claude" }, night: { type: "claude" } }, ["LINA", "Claude Code · claude", "Claude Code · night"]],
      ["a key that reads like a tool", { codex: { type: "command", argv: ["codex"] }, "Codex": { type: "command", argv: ["other"] } }, ["LINA", "Codex · codex", "Codex"]],
      ["a key that reads like a longer name", { claude: { type: "claude" }, night: { type: "claude" }, "Claude Code · night": { type: "command" } }, ["LINA", "Claude Code · claude", "Claude Code · night · night", "Claude Code · night"]],
      ["a key that reads like the built-in one", { "LINA": { type: "command" } }, ["LINA · lina-engine", "LINA"]],
    ])("%s never share a name", (_, table, names) => {
      expect(namesIn(runners(table))).toEqual(names);
      expect(new Set(names).size).toBe(names.length);
    });

    test("its name does not follow its model, and a removed one keeps its own", () => {
      const now = runners({ claude: { type: "claude" } });
      expect(runnerName("claude", mergePatch(now, { worker: { runners: { claude: { model: "openai/model-c:high" } } } }))).toBe("Claude Code");
      expect(runnerName("codex", now)).toBe("Codex");
      expect(runnerName("dsh", now)).toBe("dsh");
    });

    test.each([
      ["a runner's model", { worker: { runners: { codex: { model: "anthropic/model-b:high" } } } }, "Codex 모델 바뀜"],
      ["a runner's fallback", { worker: { runners: { codex: { fallback_model: "openai/model-d" } } } }, "Codex 대체 모델 바뀜"],
      ["the fallback", { worker: { models: { fallback: "openai/model-d" } } }, "대체 모델 바뀜"],
      ["a mode's default", { worker: { models: { defaults: { code: "openai/model-d" } } } }, "code 기본 모델 바뀜"],
      ["a use", { model_uses: { goal: { model: "openai/model-d" } } }, "목표 모델 바뀜"],
    ])("a history line says that %s changed and names no model", (_, patch, words) => {
      const before = currentSettings(scene.settings), after = mergePatch(before, patch), changes = diffFields(before, after);
      expect(changesLine({ rev: "r9", base: "r8", at: 0, by: { kind: "cli", principal: "", device: "" }, changes }, after)).toBe(words);
      for (const values of [changedValues(changes, after), undoValues(changes, after)]) expect(values).toEqual([{ label: words, from: "", to: "" }]);
    });

    test.each([true, false])("the search finds a runner by its tool, its key and never by its model (wide %s)", async (wide) => {
      const view = await open("#/settings", makeSrc(), wide);
      search(view, "codex");
      await waitFor(() => expect(links(view).map((link) => link.getAttribute("href"))).toEqual(["#/settings/runner/codex"]));
      for (const query of ["model-c", "작업 모델", "기본 모델"]) { search(view, query); await waitFor(() => expect(links(view)).toEqual([])); }
      search(view, W.defaultRunner);
      await waitFor(() => expect(links(view).map((link) => link.getAttribute("href"))).toEqual(["#/settings/default-runner"]));
    });
  });

  describe("a runner's saved models", () => {
    const runner = (source: SyntheticSource, name = "codex") => currentSettings(source.scene.settings).worker!.runners![name];

    test("access and on or off send no model and leave both as saved", async () => {
      const source = makeSrc(), patch = vi.spyOn(source, "patchSettings"), view = await open("#/settings/runner/codex", source), { model, fallback_model } = runner(source);
      fireEvent.change(within(view.getByTestId("runner-access")).getByRole("combobox"), { target: { value: "full" } });
      fireEvent.click(view.getByRole("switch", { name: `Codex ${W.turnOn}` }));
      await waitFor(() => expect(runner(source)).toMatchObject({ access: "full", on: false }));
      expect(patch.mock.calls.map(([sent]) => sent)).toEqual([{ worker: { runners: { codex: { access: "full" } } } }, { worker: { runners: { codex: { on: false } } } }]);
      expect(runner(source)).toMatchObject({ model, fallback_model });
    });

    // The core keeps the thinking level at the end of the model's value, so the saved model goes along unchanged.
    test.each(["openai/model-c", "openai/model-retired"])("a thinking level leaves %s and the fallback as saved", async (model) => {
      const source = makeSrc();
      expect(source.settingsPatchedElsewhere({ worker: { runners: { codex: { model: `${model}:high` } } } })).toMatchObject({ ok: true });
      const patch = vi.spyOn(source, "patchSettings"), view = await open("#/settings/runner/codex/effort", source);
      fireEvent.click(await view.findByRole("radio", { name: "낮음" }));
      await waitFor(() => expect(runner(source)).toMatchObject({ model: `${model}:low`, fallback_model: "anthropic/model-b" }));
      expect(patch).toHaveBeenCalledExactlyOnceWith({ worker: { runners: { codex: { model: `${model}:low` } } } }, expect.any(String));
    });

    test("a kept thinking level goes to the model another window saved meanwhile, and names no model", async () => {
      const source = makeSrc(), real = source.patchSettings.bind(source);
      vi.spyOn(source, "patchSettings").mockImplementationOnce(async (...args) => { source.settingsPatchedElsewhere({ worker: { runners: { codex: { model: "anthropic/model-b:high" } } } }); return real(...args); });
      const view = await open("#/settings/runner/codex/effort", source);
      fireEvent.click(await view.findByRole("radio", { name: "낮음" }));
      await view.findByTestId("settings-conflict");
      expect(view.getByTestId("settings-conflict").querySelector(".settings-changes:last-of-type")?.textContent).toBe(`${S.changed}Codex ${W.effort}높음→낮음`);
      fireEvent.click(view.getByTestId("conflict-save"));
      await waitFor(() => expect(runner(source).model).toBe("anthropic/model-b:low"));
    });
  });

  test("a saved choice by use outlives a device change saved over another window's, and its undo", async () => {
    const source = makeSrc("stale"), uses = { goal: { model: "anthropic/model-a", reasoning_effort: "high" }, subagent: { L: { model: "openai/model-retired", reasoning_effort: "low" } } } as const;
    expect(source.settingsPatchedElsewhere({ model_uses: uses })).toMatchObject({ ok: true });
    const saved = () => currentSettings(source.scene.settings), patch = vi.spyOn(source, "patchSettings");
    const view = await open("#/settings/devices", source);
    fireEvent.click(view.getByRole("switch", { name: "모래톱 켜기" }));
    fireEvent.click(await view.findByTestId("conflict-save"));
    await waitFor(() => expect(saved().devices?.nodes?.["모래톱"].off).toBe(true));
    expect(patch.mock.calls.filter(([sent]) => "model_uses" in sent)).toEqual([]);
    expect(saved().model_uses).toEqual(uses);
    await act(async () => { window.location.hash = "#/settings/history"; });
    await waitFor(() => expect((view.getByTestId("rollback") as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(view.getByTestId("rollback"));
    fireEvent.click(await view.findByTestId("rollback-confirm"));
    await waitFor(() => expect(saved().devices?.nodes?.["모래톱"].off).toBeUndefined());
    expect(saved().model_uses).toEqual(uses);
  });
});

describe("an address of a removed model page", () => {
  const settled = async (view: Pick<View, "findByTestId" | "queryByTestId">) => {
    await view.findByTestId("screen-settings");
    expect([window.location.hash, view.queryByTestId("setting-page")]).toEqual(["#/settings", null]);
  };
  const former = ["#/settings/models", "#/settings/models/goal", "#/settings/models?from=chat", "#/settings/fallback", "#/settings/runner/codex/model", "#/settings/runner/codex/fallback", "#/settings/runner/a%2Fb/model", "#/settings/runner/a%2Fb/fallback"];

  test.each(former.flatMap((hash) => [[hash, true], [hash, false]] as const))("%s opens Settings (wide %s)", async (hash, wide) => {
    await settled(await openApp(hash, { source: makeSrc(), wide }));
  });

  test.each([true, false])("Back never returns to one followed inside the app (wide %s)", async (wide) => {
    const view = await openApp("#/me", { source: makeSrc(), wide });
    await act(async () => { navigate("#/settings/models"); });
    await settled(view);
    await act(async () => { navigate("#/settings/usage"); });
    await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe("usage"));
    await act(async () => { window.history.back(); });
    await settled(view);
    await act(async () => { window.history.back(); });
    await view.findByTestId("screen-me");
    expect(window.location.hash).toBe("#/me");
  });

  test.each([true, false])("Back never returns to one a session kept from before the page was removed (wide %s)", async (wide) => {
    sessionStorage.setItem("lina-app:paths", JSON.stringify({ active: "settings", paths: { settings: ["#/me", "#/settings/models", "#/settings/usage"] } }));
    setWide(wide);
    window.history.replaceState({ i: 0 }, "", "/app/#/me");
    window.history.pushState({ i: 1 }, "", "#/settings/models");
    window.history.pushState({ i: 2 }, "", "#/settings/usage");
    const view = render(<App store={new Store(makeSrc())} />);
    await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe("usage"));
    await act(async () => { window.history.back(); });
    await settled(view);
  });

  test("a session kept on one opens Settings", async () => {
    sessionStorage.setItem("lina-app:paths", JSON.stringify({ active: "settings", paths: { settings: ["#/me", "#/settings/models"] } }));
    setWide(true);
    window.history.replaceState({ i: 1 }, "", "/app/#/settings/models");
    await settled(render(<App store={new Store(makeSrc())} />));
  });
});

describe("what a setting is and where it leads", () => {
  test("the menu lists the devices while one is open, each named with its state", async () => {
    const view = await open("#/settings/usage");
    expect(view.queryByRole("list", { name: S.deviceList })).toBeNull();
    view.unmount();
    const device = await open("#/settings/device/" + encodeURIComponent("모래톱")), list = within(device.getByRole("list", { name: S.deviceList }));
    expect(list.getAllByRole("link").map((link) => link.getAttribute("aria-label"))).toContain(`물레방아 · ${W.offline} · ${W.toolFailing("글결")}`);
  });

  test("the menu's own Back leads to Me, and only a nested page has one of its own", async () => {
    const view = await open("#/settings/usage");
    expect(view.queryByTestId("back")).toBeNull();
    fireEvent.click(view.getByTestId("settings-back"));
    await view.findByTestId("screen-me");
    view.unmount();
    expect((await open("#/settings/default-runner")).getByTestId("back")).toBeTruthy();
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

  test.each([500, 422])("two kept choices, the first refused with %s: both are still offered", async (status) => {
    const node = (id: string) => ({ devices: { nodes: { [id]: { off: true } } } });
    let view = { writable: true, revision: { id: "r1" }, settings: { devices: { nodes: { a: {}, b: {} } } } } as unknown as SettingsView, answer = 412;
    const store = { get: () => view, status: () => "ok", write: async () => ({ ok: false, status: answer, detail: null }), invalidate: async () => { view = { ...view, revision: { ...view.revision, id: "r2" } }; } } as unknown as Store;
    const note = vi.fn(), edits = new SettingsEdits(store, { note }, () => {});
    edits.change("device:a:off", node("a")); edits.change("device:b:off", node("b"));
    await waitFor(() => expect(edits.held?.mine).toHaveLength(2));
    answer = status;
    edits.saveHeld();
    await waitFor(() => expect(edits.error("device:a:off")).toBeTruthy());
    await waitFor(() => expect(edits.held?.mine).toHaveLength(2));
  });

  test("a newer choice for the same field, made while a refusal is read again, replaces the kept one", async () => {
    const off = (id: string) => ({ devices: { nodes: { [id]: { off: true } } } });
    let view = { writable: true, revision: { id: "r1" }, settings: { devices: { nodes: { a: {}, b: {} } } } } as unknown as SettingsView, answer = 412, wait: Promise<void> | null = null;
    const store = { get: () => view, status: () => "ok", write: async () => ({ ok: false, status: answer, detail: null }), invalidate: async () => { await wait; view = { ...view, revision: { ...view.revision, id: "r2" } }; } } as unknown as Store;
    const edits = new SettingsEdits(store, { note: () => {} }, () => {}), gate = openGate();
    edits.change("device:a:off", off("a")); edits.change("device:b:off", off("b"));
    await waitFor(() => expect(edits.held?.mine).toHaveLength(2));
    answer = 500; wait = gate.promise;
    edits.saveHeld();
    await waitFor(() => expect(edits.error("device:a:off")).toBeTruthy());
    edits.change("device:a:off", { devices: { nodes: { a: { off: null } } } });
    gate.open();
    await waitFor(() => expect(edits.held?.mine.map(({ path }) => path)).toEqual(["devices.nodes.b.off"]));
  });

  test("a lost choice is not offered in place of a newer one made while the settings are read again", async () => {
    const off = (value: true | null) => ({ devices: { nodes: { a: { off: value } } } }), at = (id: string, node: object) => ({ writable: true, revision: { id }, settings: { devices: { nodes: { a: node } } } }) as unknown as SettingsView;
    let view = at("r1", {}), saved = view;
    const gate = openGate(), write = vi.fn(async () => { saved = at(`r${write.mock.calls.length + 1}`, { off: true }); return { ok: true, status: 200, data: { revision: saved.revision } }; });
    // The read after the first save fails, so the choice waiting behind it loses; the read that follows is slow.
    const invalidate = vi.fn(async () => { if (invalidate.mock.calls.length === 1) return; await gate.promise; view = saved; });
    const edits = new SettingsEdits({ get: () => view, status: () => "ok", write, invalidate } as unknown as Store, { note: () => {} }, () => {});
    edits.change("device:a:off", off(true)); edits.change("device:a:off", off(null));
    await waitFor(() => expect(invalidate).toHaveBeenCalledTimes(2));
    edits.change("device:a:off", off(true));
    gate.open();
    await waitFor(() => expect(edits.busy).toBe(false));
    expect(write).toHaveBeenCalledTimes(2);
    expect(edits.held).toBeNull();
  });

  test("an older kept choice is not offered in place of a newer one made while its save runs", async () => {
    const cap = (value: number) => ({ devices: { nodes: { a: { cap: value } } } });
    let view = { writable: true, revision: { id: "r1" }, settings: { devices: { nodes: { a: { cap: 1 } } } } } as unknown as SettingsView, answer = 412, wait: Promise<void> | null = null;
    const write = vi.fn(async () => { await wait; return { ok: false, status: answer, detail: null }; });
    const store = { get: () => view, status: () => "ok", write, invalidate: async () => { view = { ...view, revision: { ...view.revision, id: "r2" } }; } } as unknown as Store;
    const edits = new SettingsEdits(store, { note: () => {} }, () => {}), gate = openGate();
    edits.change("device:a:cap", cap(3));
    await waitFor(() => expect(edits.held?.mine).toHaveLength(1));
    answer = 500; wait = gate.promise;
    edits.saveHeld();
    await waitFor(() => expect(write).toHaveBeenCalledTimes(2));
    edits.change("device:a:cap", cap(5));
    gate.open();
    await waitFor(() => expect(edits.error("device:a:cap")).toBeTruthy());
    await waitFor(() => expect(edits.busy).toBe(false));
    expect(edits.held).toBeNull();
  });

  test("a kept choice is not settled against a copy that could not be read again", () => {
    const at = (id: string, node: object) => ({ writable: true, revision: { id }, settings: { devices: { nodes: { a: node } } } }) as unknown as SettingsView;
    let view = at("r1", {}), status = "ok";
    const store = { get: () => view, status: () => status, write: async () => ({ ok: false, status: 412, detail: null }), invalidate: async () => { status = "failed"; } } as unknown as Store;
    const note = vi.fn(), edits = new SettingsEdits(store, { note }, () => {});
    edits.change("device:a:off", { devices: { nodes: { a: { off: null } } } });
    return waitFor(() => expect(note).toHaveBeenCalledOnce()).then(() => {
      expect(edits.held).toBeNull();
      view = at("r2", { off: true }); status = "ok";
      expect(edits.held?.mine).toHaveLength(1);
    });
  });

  test("the banner cannot save once the settings are read-only, and keeps the choice", async () => {
    const { view } = await lose(), { source, store } = view, read = source.read.bind(source), readonly = { ...store.get("settings")!, writable: false };
    vi.spyOn(source, "read").mockImplementation(((route: Parameters<typeof read>[0], id?: string) => (route === "settings" ? Promise.resolve({ kind: "data", at: 1, data: readonly }) : read(route, id))) as typeof source.read);
    await act(async () => { await store.invalidate([["settings"]]); });
    expect((view.getByTestId("conflict-save") as HTMLButtonElement).disabled).toBe(true);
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

test("a change cannot be undone while a newer one is missing from the history", async () => {
  const source = makeSrc(), view = await open("#/settings/history", source), button = () => view.getByTestId("rollback") as HTMLButtonElement;
  await waitFor(() => expect(button().disabled).toBe(false));
  failReads(source, "settingsHistory", { kind: "failed", offline: false, at: 1 });
  await act(async () => { source.settingsPatchedElsewhere({ devices: { nodes: { "모래톱": { cap: 7 } } } }); });
  await waitFor(() => expect(view.store.get("settings")!.revision.id).toBe(source.scene.settings.history.at(-1)!.rev));
  expect(button().disabled).toBe(true);
  await waitFor(() => expect(view.getByTestId("history-failed").textContent).toContain(W.readFailed()));
});

test("a failed read of the history can be tried again", async () => {
  const source = makeSrc(), view = await open("#/settings/history", source), button = () => view.getByTestId("rollback") as HTMLButtonElement;
  await waitFor(() => expect(button().disabled).toBe(false));
  failReads(source, "settingsHistory", { kind: "failed", offline: false, at: 1 });
  await act(async () => { source.settingsPatchedElsewhere({ devices: { nodes: { "모래톱": { cap: 7 } } } }); });
  const retry = await within(await within(view.getByTestId("setting-page")).findByRole("alert")).findByRole("button", { name: W.retry });
  vi.restoreAllMocks();
  fireEvent.click(retry);
  await waitFor(() => expect(button().disabled).toBe(false));
  expect(view.queryByRole("button", { name: W.retry })).toBeNull();
});

test("an open undo question closes when another window makes a newer change", async () => {
  const source = makeSrc(), view = await open("#/settings/history", source), button = () => view.getByTestId("rollback") as HTMLButtonElement;
  await waitFor(() => expect(button().disabled).toBe(false));
  fireEvent.click(button());
  await view.findByTestId("rollback-question");
  await act(async () => { source.settingsPatchedElsewhere({ devices: { nodes: { "솔방울": { cap: 9 } } } }); });
  await waitFor(() => expect(view.queryByTestId("rollback-question")).toBeNull());
  await waitFor(() => expect(button().disabled).toBe(false));
});

test("a change cannot be undone while another is being saved", async () => {
  const source = makeSrc(), real = source.patchSettings.bind(source), gate = openGate();
  vi.spyOn(source, "patchSettings").mockImplementation(async (...args) => { await gate.promise; return real(...args); });
  const view = await open("#/settings/devices", source);
  fireEvent.click(view.getByRole("switch", { name: "모래톱 켜기" }));
  await act(async () => { window.location.hash = "#/settings/history"; });
  const button = async () => (await view.findByTestId("rollback")) as HTMLButtonElement;
  await waitFor(() => expect(view.queryAllByTestId("history-row").length).toBeGreaterThan(0));
  expect((await button()).disabled).toBe(true);
  await act(async () => { gate.open(); });
  await waitFor(async () => expect((await button()).disabled).toBe(false));
});

test("a conflict another window settled while it was shown does not come back", async () => {
  const at = (id: string, node: object) => ({ writable: true, revision: { id }, settings: { devices: { nodes: { a: node } } } }) as unknown as SettingsView;
  let view = at("r1", {});
  const store = { get: () => view, status: () => "ok", write: async () => ({ ok: false, status: 412, detail: null }), invalidate: async () => { view = at("r2", { cap: 3 }); } } as unknown as Store;
  const note = vi.fn(), edits = new SettingsEdits(store, { note }, () => {});
  edits.change("device:a:off", { devices: { nodes: { a: { off: true } } } });
  await waitFor(() => expect(edits.held).not.toBeNull());
  view = at("r3", { cap: 3, off: true });
  expect(edits.held).toBeNull();
  view = at("r4", { cap: 3 });
  expect(edits.held).toBeNull();
});

test("a lost change that already equals the saved value does not come back later", async () => {
  const node = (off: boolean) => ({ devices: { nodes: { a: off ? { off: true } : {} } } });
  const at = (id: string, off: boolean) => ({ writable: true, revision: { id }, settings: node(off) }) as unknown as SettingsView;
  let view = at("r1", false);
  const store = {
    get: () => view, status: () => "ok",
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
  expect(changedValues([{ path: "notifications.enabled", from: null, to: false }], currentSettings(settings))).toEqual([{ label: W.bell, from: W.switchOn, to: W.switchOff }]);
});

test("quiet hours in old history lines read as words", () => {
  const { settings } = makeSrc().scene;
  expect(changedValues([{ path: "dnd.enabled", from: false, to: true }], currentSettings(settings))).toEqual([{ label: "방해 금지", from: W.switchOff, to: W.switchOn }]);
});

describe("change lines as the core records them, one per field and without an empty side", () => {
  const leaves = (value: unknown, path: string[] = []): [string, unknown][] =>
    value && typeof value === "object" && !Array.isArray(value) && Object.keys(value).length ? Object.entries(value).flatMap(([key, each]) => leaves(each, [...path, key])) : [[path.join("."), value]];
  const recorded = (before: Settings, after: Settings) => {
    const was = new Map(leaves(before)), is = new Map(leaves(after));
    return [...new Set([...was.keys(), ...is.keys()])].filter((path) => JSON.stringify(was.get(path)) !== JSON.stringify(is.get(path)))
      .map((path) => ({ path, ...(was.has(path) ? { from: was.get(path) } : {}), ...(is.has(path) ? { to: is.get(path) } : {}) }) as SettingsChange);
  };
  const { settings: scene } = makeSrc().scene, start = currentSettings(scene);
  const device = { devices: { nodes: { "새노드": { host: "node-a", cap: 3 } } } };
  const labels = (values: ReturnType<typeof changedValues>) => values.map(({ label }) => label);

  test.each([
    ["device", device, "새노드"],
    ["alias", { worker: { models: { aliases: { quick: { provider: "anthropic", id: "model-a" } } } } }, W.alias("quick")],
    ["runner", { worker: { runners: { extra: { type: "claude", model: "anthropic/model-a", on: true } } } }, "Claude Code · extra"],
  ])("an added %s is one line, and its undo removes it", (_, patch, name) => {
    const after = mergePatch(start, patch), lines = recorded(start, after);
    expect(labels(changedValues(lines, after))).toEqual([W.added(name)]);
    expect(labels(undoValues(lines, after))).toEqual([W.remove(name)]);
  });

  // A device that joined is listed without a settings entry, and the built-in runner needs none: their first change makes the entry.
  const unlisted = mergePatch(start, { devices: { nodes: { "모래톱": null } } });
  test.each([
    ["switched off", { off: true }, W.takesWork, W.switchOff, W.switchOn],
    ["given a limit", { cap: 3 }, W.concurrency, "3", "1"],
  ])("undoing the first change of a joined device, %s, resets the value and does not remove the device", (_, fields, word, from, to) => {
    const after = mergePatch(unlisted, { devices: { nodes: { "모래톱": fields } } }), value = { label: `모래톱 ${word}`, from, to };
    expect(undoValues(recorded(unlisted, after), after)).toEqual([value]);
    expect(changedValues(recorded(after, unlisted), unlisted)).toEqual([value]);
  });

  test("the first access choice of the built-in runner names the access", () => {
    const before = mergePatch(start, { worker: { runners: { "lina-engine": null } } }), after = mergePatch(before, { worker: { runners: { "lina-engine": { type: "lina-engine", access: "full" } } } });
    // The app writes the runner's type along with the choice; that line is no choice of anyone.
    for (const values of [changedValues, undoValues]) expect(labels(values(recorded(before, after), after))).toEqual([expect.stringContaining(W.access)]);
  });

  test("a device with a dot in its name is not taken for another one added or removed", () => {
    const before = mergePatch(start, { devices: { nodes: { "새.노드": { host: "h", off: true } } } }), after = mergePatch(before, { devices: { nodes: { "새.노드": { off: null } } } }), lines = recorded(before, after);
    for (const label of labels([...changedValues(lines, after), ...undoValues(lines, after)])) expect([W.added("새"), W.remove("새")]).not.toContain(label);
  });

  test("a device whose name starts with another one's name and a dot keeps its own lines", () => {
    const after = mergePatch(start, { devices: { nodes: { "새": { host: "node-a" }, "새.노드": { host: "node-b", cap: 3 } } } }), lines = recorded(start, after);
    for (const words of [labels(changedValues(lines, after)), labels(undoValues(lines, after))]) expect(words.filter((label) => label.includes("새.노드"))).toHaveLength(2);
  });

  test("a removed device is one line, and its undo adds it", () => {
    const after = mergePatch(start, { devices: { nodes: { "모래톱": null } } }), lines = recorded(start, after);
    expect(labels(changedValues(lines, after))).toEqual([W.remove("모래톱")]);
    expect(labels(undoValues(lines, after))).toEqual([W.added("모래톱")]);
  });

  test("a first value for one field of a kept or since removed device is not an added device", () => {
    const before = mergePatch(start, device), after = mergePatch(before, { devices: { nodes: { "새노드": { fast: true } } } });
    for (const now of [after, start]) expect(changedValues(recorded(before, after), now)).toEqual([{ label: `새노드 ${W.fastMachine}`, from: W.switchOff, to: W.switchOn }]);
  });

  test("a first value for a device the settings do not list yet is offered as that value", () => {
    const mine = diffFields(start, mergePatch(start, { devices: { nodes: { "새노드": { off: true } } } }));
    expect(changedValues(mine, start)).toEqual([{ label: `새노드 ${W.takesWork}`, from: W.switchOn, to: W.switchOff }]);
  });

  describe("a changed model or command says that it changed, without a value", () => {
    const alias = { provider: "openai", id: "zz-old", thinking: "low" }, codex = (fields: object) => ({ worker: { runners: { codex: fields } } }), aliases = (fields: object) => ({ worker: { models: { aliases: fields } } });
    const before = mergePatch(start, {
      worker: { models: { aliases: { quick: alias, "quick.2": alias } }, runners: { codex: { follow_up_argv: ["codex", "zz-old"], model_args: ["--model", "zz-old"] }, "night.2": { type: "command", argv: ["zz-old"], model: "openai/zz-old" } } },
      devices: { nodes: { "모래톱": { model_check: "http://zz-old.invalid/v1/models" } } }, intake: { model: "openai/zz-old" },
    });
    const line = (changes: SettingsChange[], settings: Settings) => changesLine({ rev: "r9", base: "r8", at: 0, by: { kind: "cli", principal: "", device: "" }, changes }, settings);

    test.each([
      ["an alias's model", aliases({ quick: { id: "zz-new" } }), "quick 별칭 바뀜"],
      ["an alias's service and model", aliases({ quick: { provider: "zz-new", id: "zz-new" } }), "quick 별칭 바뀜"],
      ["an alias with a dot in its name", aliases({ "quick.2": { id: "zz-new" } }), "quick.2 별칭 바뀜"],
      ["a command", codex({ argv: ["codex", "--model", "zz-new"] }), "Codex 명령 바뀜"],
      ["a follow-up command", codex({ follow_up_argv: ["codex", "zz-new"] }), "Codex 명령 바뀜"],
      ["a command's model arguments", codex({ model_args: ["--model", "zz-new"] }), "Codex 명령 바뀜"],
      ["every part of a command", codex({ argv: ["codex", "zz-new"], follow_up_argv: null, model_args: ["zz-new"] }), "Codex 명령 바뀜"],
      ["a field of a tool the contract does not list", codex({ engine: { name: "zz-new" } }), "Codex engine.name 바뀜"],
      ["the model of a tool with a dot in its name", { worker: { runners: { "night.2": { model: "openai/zz-new:high" } } } }, "night.2 모델 바뀜"],
      ["the command of a tool with a dot in its name", { worker: { runners: { "night.2": { argv: ["zz-new"] } } } }, "night.2 명령 바뀜"],
      ["a device's model address", { devices: { nodes: { "모래톱": { model_check: "http://zz-new.invalid/v1/models" } } } }, "모래톱 모델 확인 주소 바뀜"],
      ["the model that sorts requests", { intake: { model: "openai/zz-new" } }, "요청 분류 모델 바뀜"],
    ])("%s", (_, patch, words) => {
      const after = mergePatch(before, patch), changes = recorded(before, after);
      expect(line(changes, after)).toBe(words);
      for (const values of [changedValues(changes, after), undoValues(changes, after)]) expect(values).toEqual([{ label: words, from: "", to: "" }]);
    });

    test("an alias's thinking level alone still says the level", () => {
      const after = mergePatch(before, aliases({ quick: { thinking: "high" } })), changes = recorded(before, after), label = `quick 별칭 ${W.effort}`;
      expect(line(changes, after)).toBe(`${label} 높음`);
      expect([changedValues(changes, after), undoValues(changes, after)]).toEqual([[{ label, from: "낮음", to: "높음" }], [{ label, from: "높음", to: "낮음" }]]);
    });

    const elsewhere = { worker: { models: { aliases: { quick: { id: "zz-new" } } }, runners: { codex: { argv: ["codex", "--model", "zz-new"] } } } };
    const quick = () => { const source = makeSrc(); expect(source.settingsPatchedElsewhere(aliases({ quick: alias }))).toMatchObject({ ok: true }); return source; };
    const named = () => document.body.innerHTML.match(/[^<>]*(?:zz-|model-[a-d]\b)[^<>]*/g);

    test.each([true, false])("on the history and in the question before an undo (wide %s)", async (wide) => {
      const source = quick();
      expect(source.settingsPatchedElsewhere(elsewhere)).toMatchObject({ ok: true });
      const view = await openApp("#/settings/history", { source, wide });
      await waitFor(() => expect((view.getByTestId("rollback") as HTMLButtonElement).disabled).toBe(false));
      fireEvent.click(view.getByTestId("rollback"));
      const question = await view.findByTestId("rollback-question");
      expect(view.getAllByTestId("history-row")[0].textContent).toContain("quick 별칭 바뀜 외 1개");
      for (const place of [question, view.getByTestId("latest-values")]) expect([...place.querySelectorAll(".settings-changes li")].map((each) => each.textContent)).toEqual(["quick 별칭 바뀜", "Codex 명령 바뀜"]);
      expect(named()).toBeNull();
    });

    test.each([true, false])("beside a kept change (wide %s)", async (wide) => {
      const source = quick(), real = source.patchSettings.bind(source);
      vi.spyOn(source, "patchSettings").mockImplementationOnce(async (...args) => { source.settingsPatchedElsewhere(elsewhere); return real(...args); });
      const view = await openApp("#/settings/runner/codex/effort", { source, wide });
      fireEvent.click(await view.findByRole("radio", { name: "낮음" }));
      const banner = await view.findByTestId("settings-conflict");
      expect([...banner.querySelectorAll(".settings-changes li")].map((each) => each.textContent)).toEqual(["quick 별칭 바뀜", "Codex 명령 바뀜", `${S.changed}Codex ${W.effort}보통→낮음`]);
      expect(named()).toBeNull();
    });
  });
});

test("adding a node stays open while the settings cannot be read", async () => {
  const source = makeSrc();
  failReads(source, "settings", { kind: "failed", offline: false, at: 1 });
  const view = await openApp("#/nodes", { source, wide: true });
  await view.findByTestId("node-join");
  await waitFor(() => expect(view.store.status("settings")).toBe("failed"));
  expect((view.getByTestId("node-join") as HTMLButtonElement).disabled).toBe(false);
});

test.each([
  ["reasoning_effort", "max", "low", true],
  ["timezone", "Asia/Seoul", "Europe/Paris", true],
  ["specialty", "Same", "Same", false],
] as const)("an agent's %s saved elsewhere is named before mine replaces it, unless it is the same", async (key, mine, theirs, named) => {
  const source = makeSrc(), app = await openApp("#/talk/ag-1/settings", { source }), save = vi.spyOn(source, "patchAgent");
  const input = await waitFor(() => { const found = document.querySelector<HTMLInputElement>(`.agent-settings [name=${key}]`); if (!found) throw new Error("no field"); return found; });
  const form = input.closest("form")!;
  key === "reasoning_effort" ? fireEvent.change(input, { target: { value: mine } }) : fireEvent.input(input, { target: { value: mine } });
  await act(async () => { await source.patchAgent("ag-1", { [key]: theirs }); await app.store.invalidate([["agents"]]); });
  save.mockClear();
  fireEvent.submit(form);
  if (named) {
    await waitFor(() => expect(within(form).getByRole("alert").textContent).toContain(S.conflict));
    expect(save).not.toHaveBeenCalled();
    fireEvent.submit(form);
  }
  await waitFor(() => expect(save).toHaveBeenCalledExactlyOnceWith("ag-1", { [key]: mine }));
});

test("an agent's role saved elsewhere while the save reads the agent again is named too", async () => {
  const source = makeSrc(), app = await openApp("#/talk/ag-1/settings", { source }), real = source.agentSettings.bind(source), gate = openGate(), save = vi.spyOn(source, "patchAgent");
  const input = await waitFor(() => { const found = document.querySelector<HTMLInputElement>(".agent-settings [name=specialty]"); if (!found) throw new Error("no field"); return found; });
  const form = input.closest("form")!;
  vi.spyOn(source, "agentSettings").mockImplementation(async (id) => { await gate.promise; return real(id); });
  fireEvent.input(input, { target: { value: "Mine" } });
  fireEvent.submit(form);
  await act(async () => { await source.patchAgent("ag-1", { specialty: "Theirs" }); await app.store.invalidate([["agents"]]); });
  save.mockClear();
  await act(async () => { gate.open(); });
  await waitFor(() => expect(within(form).getByRole("alert").textContent).toContain("Theirs"));
  expect(save).not.toHaveBeenCalled();
});

describe.each([true, false])("warnings on the settings (wide %s)", (wide) => {
  const box = (view: View) => [view.queryByTestId("settings-warnings"), view.container.querySelector(".settings-notice")];

  test("saved models no run reads warn of nothing, and the accounts behind them stay on their page", async () => {
    const source = makeSrc(), at = Math.floor(Date.now() / 1000);
    currentSettings(source.scene.settings).worker = {
      runners: { claude: { type: "claude", model: "anthropic/spent" }, codex: { type: "command", argv: ["codex"], model: "openai/bare", fallback_model: "anthropic/spent" } },
      models: { defaults: { research: "openai/bare" }, fallback: "anthropic/spent" },
    };
    source.scene.settings.models.splice(0, Infinity,
      { provider: "anthropic", id: "spent", state: "out_of_quota", left: 0, resetAt: at + 5 * 3600, accounts: 1 },
      { provider: "openai", id: "bare", state: "no_account", left: null, resetAt: null, accounts: 0 });
    const openAt = (hash: string) => openApp(hash, { source: new SyntheticSource({ scene: source.scene }), wide });
    const index = await openAt("#/settings");
    await waitFor(() => expect(index.getByTestId("index-accounts").textContent).toContain("Claude, ChatGPT"));
    expect(index.store.get("settingsModels")?.warnings).toHaveLength(4);
    expect(box(index)).toEqual([null, null]);
    index.unmount();
    for (const name of ["claude", "codex"]) {
      const tool = await openAt("#/settings/runner/" + name);
      await tool.findByTestId("runner-access");
      await waitFor(() => expect(tool.store.status("settingsModels")).toBe("ok"));
      expect(box(tool)).toEqual([null, null]);
      tool.unmount();
    }
    const accounts = await openAt("#/settings/accounts");
    expect((await accounts.findAllByTestId("service-quota")).map((row) => [".title", ".settings-value"].map((part) => row.querySelector(part)?.textContent))).toEqual([["Claude", "다 씀 · 5시간 후"], ["ChatGPT", "계정 없음"]]);
  });

  test("what the settings read itself warns of is shown, three lines and the number of the rest", async () => {
    const source = makeSrc(), { devices, worker } = currentSettings(source.scene.settings), names = ["모래톱", "솔방울", "징검돌"];
    devices!.nodes!["모래톱"].cap = 0; devices!.nodes!["솔방울"].cap = 0; devices!.nodes!["징검돌"].named_cap = 0;
    worker!.default_runner = "gone";
    const view = await openApp("#/settings", { source, wide });
    expect((await view.findAllByTestId("settings-warning")).map((line) => line.textContent)).toEqual(names.map((name, index) => "devices.nodes." + name + (index < 2 ? ".cap" : ".named_cap") + ": must be an integer of 1 or more"));
    expect(view.getByTestId("settings-warning-more").textContent).toBe("외 1개");
    expect(within(view.getByTestId("settings-warnings")).queryByRole("link")).toBeNull();
  });
});

describe.each([true, false])("a tool that is on says nothing of its saved model's account (wide %s)", (wide) => {
  test.each([
    ["switched off", null],
    ["used up", { state: "out_of_quota", left: 0 }],
    ["without an account", { state: "no_account", left: null }],
    ["usable", { state: "ok", left: 72 }],
  ] as const)("%s", async (_, limit) => {
    const source = makeSrc(), resetAt = Math.floor(Date.now() / 1000) + 5 * 3600, { worker } = currentSettings(source.scene.settings);
    worker!.runners = { claude: { type: "claude", on: true, model: "anthropic/other" }, codex: { type: "command", argv: ["codex"], on: true, model: "openai/saved" } };
    worker!.routing = [];
    source.scene.settings.models.splice(0, Infinity, ...(limit ? [{ provider: "openai", id: "saved", resetAt, accounts: 1, ...limit }] : []));
    const openAt = async (hash: string) => {
      const view = await openApp(hash, { source: new SyntheticSource({ scene: source.scene }), wide });
      await waitFor(() => expect([view.store.status("settings"), view.store.status("settingsModels")]).toEqual(["ok", "ok"]));
      return view;
    };
    const claims = /꺼짐|다 씀|남은 양|계정 없음|확인 못 함|%|후/;
    const tool = await openAt("#/settings/runner/codex");
    await tool.findByTestId("runner-access");
    expect(tool.getByTestId("setting-page").textContent).not.toMatch(claims);
    expect(tool.getByRole("switch", { name: "Codex " + W.turnOn }).getAttribute("aria-checked")).toBe("true");
    tool.unmount();
    const choice = await openAt("#/settings/default-runner"), codex = (await choice.findByRole("radio", { name: /^Codex/ })) as HTMLButtonElement;
    expect(choice.getByTestId("setting-page").textContent).not.toMatch(claims);
    expect([codex.textContent, codex.getAttribute("aria-label"), codex.disabled]).toEqual(["CodexChatGPT", "Codex · ChatGPT", false]);
    fireEvent.click(codex);
    await waitFor(() => expect(choice.source.settingsWrites).toMatchObject([{ kind: "patch", status: 200 }]));
  });
});

test.each([["dsh", true], ["dsh", false], ["lina-engine", true], ["lina-engine", false]] as const)("%s without a saved model can be switched off and on (wide %s)", async (name, wide) => {
  const source = makeSrc(), saved = () => currentSettings(source.scene.settings).worker!.runners![name];
  delete currentSettings(source.scene.settings).worker!.runners!.dsh.model;
  const view = await openApp("#/settings/runner/" + name, { source, wide }), toggle = () => view.getByRole("switch", { name: `${name === "dsh" ? name : W.wordmark} ${W.turnOn}` });
  await view.findByTestId("runner-access");
  for (const on of [false, true]) {
    fireEvent.click(toggle());
    await waitFor(() => expect(saved()?.on).toBe(on));
    await waitFor(() => expect(toggle().getAttribute("aria-checked")).toBe(String(on)));
  }
  expect(saved()).not.toHaveProperty("model");
});

describe("what is left of each service", () => {
  const HOUR = 3600, DAY = 24 * HOUR;
  type Limit = [state: SettingsModel["state"], left: number | null, resetIn?: number | null, provider?: string];
  const shown = async (limits: readonly Limit[], wide = true) => {
    const source = makeSrc(), at = Math.floor(Date.now() / 1000);
    source.scene.settings.models.splice(0, Infinity, ...limits.map(([state, left, resetIn = null, provider = "anthropic"], index) => ({ provider, id: `secret-${index}`, state, left, resetAt: resetIn === null ? null : at + resetIn, accounts: 1 })));
    const view = await openApp("#/settings/accounts", { source, wide });
    await view.findAllByTestId("service-quota");
    const list = view.getByTestId("settings-remaining");
    expect(list.innerHTML).not.toContain("secret");
    return within(list).getAllByTestId("service-quota").map((row) => [row.querySelector(".title")?.textContent, row.querySelector(".settings-value")?.textContent, row.querySelector("progress")?.value ?? null]);
  };

  test.each<[string, Limit[], string, number | null]>([
    ["several limits show the lowest with its own reset", [["ok", 72, 3 * HOUR], ["ok", 40, 2 * DAY], ["ok", 55, 5 * HOUR]], "가장 적은 한도 · 남은 양 40% · 2일 후", 40],
    ["one limit is not called the lowest", [["ok", 72, 3 * HOUR]], "남은 양 72% · 3시간 후", 72],
    ["one limit without a reset names none", [["ok", 72]], "남은 양 72%", 72],
    ["models with the same figures count as one limit", [["ok", 72, 3 * HOUR], ["ok", 72, 3 * HOUR]], "남은 양 72% · 3시간 후", 72],
    ["equal amounts take the earliest reset, as the core does", [["ok", 40, 2 * DAY], ["ok", 40, 5 * HOUR]], "가장 적은 한도 · 남은 양 40% · 5시간 후", 40],
    ["equal amounts prefer a known reset", [["ok", 40], ["ok", 40, 5 * HOUR]], "가장 적은 한도 · 남은 양 40% · 5시간 후", 40],
    ["a limit nobody reports is not counted", [["unknown", null], ["ok", 72, 3 * HOUR]], "남은 양 72% · 3시간 후", 72],
    ["none reported says so", [["unknown", null], ["ok", null]], "한도 정보 없음", null],
    ["a zero the core does not vouch for is no number", [["unknown", 0, 5 * HOUR]], "한도 정보 없음", null],
    ["a used-up limit stands before the others", [["ok", 12, 3 * HOUR], ["out_of_quota", 0, 5 * HOUR]], "가장 적은 한도 · 다 씀 · 5시간 후", 0],
    ["the only limit used up", [["out_of_quota", 0]], "다 씀", 0],
    ["no account", [["no_account", null], ["no_account", null]], "계정 없음", null],
  ])("%s", async (_, limits, text, bar) => {
    expect(await shown(limits)).toEqual([["Claude", text, bar]]);
  });

  test.each([true, false])("each service has one line of its own (wide %s)", async (wide) => {
    expect(await shown([["ok", 72, 3 * HOUR], ["out_of_quota", 0, 5 * HOUR, "openai"], ["ok", 40, 2 * DAY], ["unknown", null, null, "google"]], wide)).toEqual([
      ["Claude", "가장 적은 한도 · 남은 양 40% · 2일 후", 40], ["ChatGPT", "다 씀 · 5시간 후", 0], ["Gemini", "한도 정보 없음", null],
    ]);
  });

  test("a failed read shows no number, with a copy read before and without one", async () => {
    const source = makeSrc(), view = await open("#/settings/accounts", source), list = () => view.getByTestId("settings-remaining");
    await waitFor(() => expect(list().querySelector("progress")).not.toBeNull());
    failReads(source, "settingsModels", { kind: "failed", offline: false, at: 1 });
    await act(async () => { await view.store.invalidate([["settingsModels"]]); });
    await waitFor(() => expect([list().querySelector("progress"), list().textContent?.match(/\d+%/), list().textContent?.includes("확인 못 함")]).toEqual([null, null, true]));
    view.unmount();
    const unread = makeSrc();
    failReads(unread, "settingsModels", { kind: "failed", offline: false, at: 1 });
    const none = await open("#/settings/accounts", unread);
    await waitFor(() => expect(none.getByTestId("settings-remaining").textContent).toContain(W.readFailed()));
    expect(none.getByTestId("settings-remaining").textContent).not.toMatch(/\d/);
  });

  test.each([true, false])("a gateway the core could not read is a failed read, not an empty list (wide %s)", async (wide) => {
    const accounts = await openApp("#/settings/accounts", { source: makeSrc("models-down"), wide });
    await waitFor(() => expect(accounts.store.status("settingsModels")).toBe("ok"));
    expect(accounts.getByTestId("settings-remaining").textContent).toBe(`${S.remaining}${W.readFailed()}`);
    accounts.unmount();
    const index = await openApp("#/settings", { source: makeSrc("models-down"), wide });
    await waitFor(() => expect(index.store.status("settingsModels")).toBe("ok"));
    expect(index.getByTestId("index-accounts").textContent).toBe(`${S.accounts}${W.readFailed()}`);
    index.unmount();
    const refused = makeSrc();
    failReads(refused, "settingsModels", { kind: "failed", offline: false, at: 1 });
    const unread = await openApp("#/settings", { source: refused, wide });
    await waitFor(() => expect(unread.getByTestId("index-accounts").textContent).toBe(`${S.accounts}${W.readFailed()}`));
  });

  test("a service list without entries says so", async () => {
    const source = makeSrc();
    source.scene.settings.models.splice(0);
    const view = await open("#/settings/accounts", source);
    await waitFor(() => expect(view.getByTestId("settings-remaining").textContent).toBe(`${S.remaining}${W.empty}`));
  });

  test.each([true, false])("it has a page of its own, first in its group, and the advanced page no longer holds it (wide %s)", async (wide) => {
    const view = await open("#/settings", makeSrc(), wide), group = view.getByTestId("index-accounts").closest("section")!;
    expect([...group.querySelectorAll("a")].map((link) => link.getAttribute("href"))[0]).toBe("#/settings/accounts");
    fireEvent.click(within(view.getByTestId("index-accounts")).getByRole("link"));
    expect((await view.findAllByTestId("service-quota")).map((row) => row.querySelector(".title")?.textContent)).toEqual(["Claude", "ChatGPT"]);
    view.unmount();
    const advanced = await openApp("#/settings/advanced", { source: makeSrc(), wide });
    await advanced.findAllByTestId("runner-access");
    await waitFor(() => expect(advanced.store.status("settingsModels")).toBe("ok"));
    expect(advanced.queryByTestId("settings-remaining")).toBeNull();
  });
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
  const locked = ["alerts", "agents", "accounts", "usage", "connections", "devices", "history", "advanced"].filter((page) => view.getByTestId(`index-${page}`).classList.contains("is-read-only"));
  expect(locked).toEqual(["agents", "connections", "devices", "history", "advanced"]);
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
  fireEvent.click(await view.findByRole("switch", { name: "Claude Code 켜기" }));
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
