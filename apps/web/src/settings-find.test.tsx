import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { ReadResult } from "../../client/src/data/source";
import type { Routes, Settings, SettingsChange, SettingsModel, SettingsView } from "../../client/src/api/client";
import { Store } from "../../client/src/data/store";
import { changedValues, changesLine, diffFields, mergePatch, parseModel, ruleLabel, runnerName, runnerTable, undoValues, withEffort } from "../../client/src/model/settings";
import { findPlaces, settingPlaces } from "../../client/src/model/settings-places";
import { SETTINGS_WORD as S } from "../../client/src/settings-words";
import { AUTOMATION, SCENARIO_WORD, W } from "../../client/src/words";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { currentSettings } from "./data/synthetic-settings";
import type { SceneAccount } from "./fixtures/synthetic";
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
    ["매일", "talk"], ["반복", "talk"], ["예약", "talk"], ["매주 반복", "talk"], ["schedule", "talk"], ["시나리오", "scenarios"], ["example", "scenarios"],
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
      ["the judge", { model_uses: { judge: { model: "openai/model-d" } } }, "답장 확인 모델 바뀜"],
    ])("a history line says that %s changed and names no model", (_, patch, words) => {
      const before = currentSettings(scene.settings), after = mergePatch(before, patch), changes = diffFields(before, after);
      expect(changesLine({ rev: "r9", base: "r8", at: 0, by: { kind: "cli", principal: "", device: "" }, changes }, after)).toBe(words);
      for (const values of [changedValues(changes, after), undoValues(changes, after)]) expect(values).toEqual([{ label: words, from: "", to: "" }]);
    });

    test("the judge's first effort is told apart from a subagent's", () => {
      const settings = currentSettings(scene.settings), changes = [{ path: "model_uses.judge.reasoning_effort", from: null, to: "low" }];
      expect(changedValues(changes, settings)).toEqual([{ label: `답장 확인 ${W.effort}`, from: W.defaultValue, to: W.effortWord.low }]);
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
    sessionStorage.setItem("lina-app:paths", JSON.stringify({ active: "settings", paths: { settings: ["#/me", "#/settings/models", "#/settings/usage"] }, signIn: null }));
    setWide(wide);
    window.history.replaceState({ i: 0, signIn: null }, "", "/app/#/me");
    window.history.pushState({ i: 1, signIn: null }, "", "#/settings/models");
    window.history.pushState({ i: 2, signIn: null }, "", "#/settings/usage");
    const view = render(<App store={new Store(makeSrc())} />);
    await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe("usage"));
    await act(async () => { window.history.back(); });
    await settled(view);
  });

  test("a session from a version that named no sign-in opens the root", async () => {
    sessionStorage.setItem("lina-app:paths", JSON.stringify({ active: "settings", paths: { settings: ["#/me", "#/settings/usage"] } }));
    setWide(true);
    window.history.replaceState({ i: 1 }, "", "/app/#/settings/usage");
    render(<App store={new Store(makeSrc())} />);
    await waitFor(() => expect(window.location.hash).toBe("#/talk"));
    expect(sessionStorage.getItem("lina-app:paths")).not.toContain("usage");
  });

  test("a session kept on one opens Settings", async () => {
    sessionStorage.setItem("lina-app:paths", JSON.stringify({ active: "settings", paths: { settings: ["#/me", "#/settings/models"] }, signIn: null }));
    setWide(true);
    window.history.replaceState({ i: 1, signIn: null }, "", "/app/#/settings/models");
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

  test("a refused thinking level is said when another window removed the model meanwhile", async () => {
    const at = (id: string, runner: object) => ({ writable: true, revision: { id }, settings: { worker: { runners: { claude: runner } } } }) as unknown as SettingsView;
    let view = at("r1", { type: "claude", model: "anthropic/model-a" });
    const store = { get: () => view, status: () => "ok", write: async () => ({ ok: false, status: 503, detail: "refused" }), invalidate: async () => { view = at("r2", { type: "claude" }); } } as unknown as Store;
    const note = vi.fn(), edits = new SettingsEdits(store, { note }, () => {});
    edits.change("runner:claude:effort", (saved) => withEffort(saved, "claude", "high"));
    await waitFor(() => expect(note.mock.calls).toEqual([["refused"]]));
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

  test("a lost choice is not offered in place of a newer one made while the settings are read again, and one of another field still is", async () => {
    const off = (value: true | null, id = "a") => ({ devices: { nodes: { [id]: { off: value } } } }), at = (id: string, node: object) => ({ writable: true, revision: { id }, settings: { devices: { nodes: { a: node, b: {} } } } }) as unknown as SettingsView;
    let view = at("r1", {}), saved = view;
    const gate = openGate(), write = vi.fn(async () => { saved = at(`r${write.mock.calls.length + 1}`, { off: true }); return { ok: true, status: 200, data: { revision: saved.revision } }; });
    // The read after the first save fails, so the choices waiting behind it lose; the read that follows is slow.
    const invalidate = vi.fn(async () => { if (invalidate.mock.calls.length === 1) return; await gate.promise; view = saved; });
    const edits = new SettingsEdits({ get: () => view, status: () => "ok", write, invalidate } as unknown as Store, { note: () => {} }, () => {});
    edits.change("device:a:off", off(true)); edits.change("device:a:off", off(null)); edits.change("device:b:off", off(true, "b"));
    await waitFor(() => expect(invalidate).toHaveBeenCalledTimes(2));
    edits.change("device:a:off", off(true));
    gate.open();
    await waitFor(() => expect(edits.busy).toBe(false));
    expect(write).toHaveBeenCalledTimes(2);
    expect(edits.held?.mine.map(({ path }) => path)).toEqual(["devices.nodes.b.off"]);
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

test("an undo pressed twice is sent once, and is told as soon as it starts", async () => {
  const gate = openGate(), write = vi.fn(async () => { await gate.promise; view = { ...view, revision: { ...view.revision, id: "r2" } }; return { ok: true, status: 200, data: { revision: view.revision } }; });
  let view = { writable: true, revision: { id: "r1" }, settings: {} } as unknown as SettingsView;
  const told: boolean[] = [];
  const store = { get: () => view, status: () => "ok", write, invalidate: async () => {} } as unknown as Store;
  const edits: SettingsEdits = new SettingsEdits(store, { note: () => {} }, () => { told.push(edits.busy); });
  const first = edits.rollback();
  expect(told).toEqual([true]);
  const second = edits.rollback();
  gate.open();
  await Promise.all([first, second]);
  expect(write).toHaveBeenCalledTimes(1);
  expect(edits.busy).toBe(false);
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

test("a change kept after a conflict is not offered to someone else who may sign in", async () => {
  let view = { writable: true, revision: { id: "r1" }, settings: { devices: { nodes: { a: {} } } } } as unknown as SettingsView;
  const store = { get: () => view, status: () => "ok", write: async () => ({ ok: false, status: 412, detail: null }), invalidate: async () => { view = { ...view, revision: { ...view.revision, id: "r2" } }; } } as unknown as Store;
  const edits = new SettingsEdits(store, { note: () => {} }, () => {});
  edits.change("device:a:off", { devices: { nodes: { a: { off: true } } } });
  await waitFor(() => expect(edits.held?.mine).toHaveLength(1));
  edits.forget();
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
  expect(changedValues([{ path: "notifications.enabled", from: null, to: false }], currentSettings(settings))).toEqual([{ label: W.notifyAll, from: W.switchOn, to: W.switchOff }]);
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
    expect([labels(changedValues(lines, after)), labels(undoValues(lines, after))]).toEqual([[W.added("새"), W.added("새.노드")], [W.remove("새"), W.remove("새.노드")]]);
  });

  test.each([
    ["rules with one label", { worker: { routing: [...(start.worker?.routing ?? []), ...["codex", "dsh"].map((runner) => ({ name: `docs-${runner}`, when: { labels_any: ["문서"] }, runner }))] } }, W.rule("문서")],
    ["entries with one name", { devices: { nodes: { mini: { host: "node-a" } } }, worker: { runners: { mini: { type: "mini" } } } }, "mini"],
  ])("two added %s are two lines, and so is their undo", (_, patch, name) => {
    const after = mergePatch(start, patch), lines = recorded(start, after);
    expect(labels(changedValues(lines, after))).toEqual([W.added(name), W.added(name)]);
    expect(labels(undoValues(lines, after))).toEqual([W.remove(name), W.remove(name)]);
  });

  const dotted = (...names: string[]) => ({ devices: { nodes: Object.fromEntries(names.map((name) => [name, { host: "node-c", cap: 2, last: { at: "zz" } }])) } });
  test.each([
    ["a device beside its shorter namesake", mergePatch(dotted("mini.2"), { devices: { nodes: { mini: { host: "node-a" } } } }), { devices: { nodes: { "mini.2": null } } }, ["mini.2"]],
    ["two devices with one beginning", dotted("a.b.c", "a.b.d"), { devices: { nodes: { "a.b.c": null, "a.b.d": null } } }, ["a.b.c", "a.b.d"]],
    ["a tool", { worker: { runners: { night: { type: "night" }, "night.2": { type: "zz", argv: ["zz"] } } } }, { worker: { runners: { "night.2": null } } }, ["night.2"]],
    ["an alias", { worker: { models: { aliases: { quick: { provider: "zz", id: "zz" }, "quick.2": { provider: "zz", id: "zz" } } } } }, { worker: { models: { aliases: { "quick.2": null } } } }, [W.alias("quick.2")]],
  ])("%s with a dot in its name is removed and added by its whole name", (_, has, gone, names) => {
    const before = mergePatch(start, has), after = mergePatch(before, gone), lines = recorded(before, after);
    expect(labels(changedValues(lines, after))).toEqual(names.map((name) => W.remove(name)));
    expect(labels(undoValues(lines, after))).toEqual(names.map((name) => W.added(name)));
    expect(labels(changedValues(recorded(after, before), before))).toEqual(names.map((name) => W.added(name)));
  });

  test("an old line of a device with a dot in its name, removed since, names that device", () => {
    const at = mergePatch(start, { devices: { nodes: { mini: { host: "node-a" } } } });
    expect(changedValues([{ path: "devices.nodes.mini.2.off", to: true } as SettingsChange], at)).toEqual([{ label: `mini.2 ${W.takesWork}`, from: W.switchOn, to: W.switchOff }]);
    expect(changedValues([{ path: "devices.nodes.mini.2.cap", to: "zz" } as unknown as SettingsChange], at)).toEqual([{ label: "mini.2 cap 바뀜", from: "", to: "" }]);
  });

  test("a changed host still shows both values", () => {
    const before = mergePatch(start, device), after = mergePatch(before, { devices: { nodes: { "새노드": { host: "node-b" } } } });
    expect(changedValues(recorded(before, after), after)).toEqual([{ label: "devices.nodes.새노드.host", from: '"node-a"', to: '"node-b"' }]);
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

  test.each(["새노드", "pc.two"].flatMap((name) => ([
    [name, { off: true }, W.takesWork, W.switchOn, W.switchOff], [name, { cap: 3 }, W.concurrency, "1", "3"],
    [name, { no_repo: true }, W.repoWork, W.switchOn, W.switchOff], [name, { fast: true }, W.fastMachine, W.switchOff, W.switchOn],
  ] as const)))("a first value for a device the settings do not list yet is offered as that value: %s %j", (name, fields, word, from, to) => {
    const mine = diffFields(start, mergePatch(start, { devices: { nodes: { [name]: fields } } }));
    expect(changedValues(mine, start)).toEqual([{ label: `${name} ${word}`, from, to }]);
  });

  describe("a changed model or command says that it changed, without a value", () => {
    const alias = { provider: "openai", id: "zz-old", thinking: "low" }, codex = (fields: object) => ({ worker: { runners: { codex: fields } } }), aliases = (fields: object) => ({ worker: { models: { aliases: fields } } });
    const before = mergePatch(start, {
      worker: { models: { aliases: { quick: alias, "quick.2": alias } }, runners: { codex: { follow_up_argv: ["codex", "zz-old"], model_args: ["--model", "zz-old"] }, "night.2": { type: "command", argv: ["zz-old"], model: "openai/zz-old" } } },
      devices: { nodes: { "모래톱": { model_check: "http://zz-old.invalid/v1/models" }, "mini.2": { host: "node-c" } } }, intake: { model: "openai/zz-old" },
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
      ["a field of a tool the contract does not list", codex({ engine: { name: "zz-new" } }), "Codex engine 바뀜"],
      ["a tool's field with a model as its key", codex({ models: { "zz-new": true } }), "Codex models 바뀜"],
      ["the type of a tool", codex({ type: "zz-new" }), "Codex type 바뀜"],
      ["an unlisted field of a device with a dot in its name", { devices: { nodes: { "mini.2": { command: { host: "zz-new" } } } } }, "mini.2 command 바뀜"],
      ["a field of a device the contract does not list", { devices: { nodes: { "모래톱": { model: "openai/zz-new" } } } }, "모래톱 model 바뀜"],
      ["a listed name below such a field", { devices: { nodes: { "모래톱": { command: { host: "zz-new", cap: "zz-new" } } } } }, "모래톱 command 바뀜"],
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
    source.scene.settings.accounts.splice(1);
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
    expect((await accounts.findAllByTestId("service-quota")).map((row) => [".title", ".settings-value"].map((part) => row.querySelector(part)?.textContent))).toEqual([["Claude", "다 씀"], ["ChatGPT", "확인 못 함"]]);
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

test.each(["team/runner", "team/model"])("the tool %s opens from its row and can be switched off", async (name) => {
  const source = makeSrc(), tools = () => currentSettings(source.scene.settings).worker!.runners!;
  tools()[name] = { type: "command", argv: ["tool"], on: true };
  const view = await openApp("#/settings/advanced", { source, wide: true });
  const link = await waitFor(() => { const found = [...view.container.querySelectorAll<HTMLAnchorElement>('a[href*="settings/runner/team"]')][0]; if (!found) throw new Error("no link"); return found; });
  await act(async () => { navigate(link.getAttribute("href")!); });
  fireEvent.click(await view.findByRole("switch", { name: `${name} ${W.turnOn}` }));
  await waitFor(() => expect(tools()[name].on).toBe(false));
  await act(async () => { navigate(view.container.querySelector('a[href$="/effort"]')!.getAttribute("href")!); });
  await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe(`runner/${name}/effort`));
  expect(view.queryByText(W.notFound)).toBeNull();
});

describe.each([true, false])("what is left of each service (wide %s)", (wide) => {
  const HOUR = 3600, DAY = 24 * HOUR, at = Math.floor(Date.now() / 1000);
  type Limit = [used: number, resetIn?: number, short?: true];
  type Account = Limit[] | "paused" | "reauth";
  type Row = [name: string, line: string, bar: number | null, ...accounts: string[]];
  type Quota = Routes["quota"];
  const soon = (resetIn?: number) => (resetIn === undefined ? null : at + resetIn);
  const scenes = (services: Record<string, Account[]>): SceneAccount[] => Object.entries(services).flatMap(([provider, accounts]) => accounts.map((account, n) => ({
    provider, id: `secret-id-${n}`, plan: "secret-plan", ...(typeof account === "string" ? { state: account, limits: [] } : { limits: account.map(([percent, resetIn, short], index) => ({ key: `custom:secret-${index}`, percent, resetAt: soon(resetIn), ...(short && { short }) })) }),
  })));
  const model = (provider: string, state: SettingsModel["state"], left: number | null = null, resetIn?: number): SettingsModel => ({ provider, id: `secret-${provider}`, state, left, resetAt: soon(resetIn), accounts: 1 });
  const sourceWith = (services: Record<string, Account[]>, models: SettingsModel[] = [], edit?: (quota: Quota) => void) => {
    const source = makeSrc();
    source.scene.settings.accounts.splice(0, Infinity, ...scenes(services));
    source.scene.settings.models.splice(0, Infinity, ...models);
    if (edit) {
      const read = source.read.bind(source);
      vi.spyOn(source, "read").mockImplementation((async (route: Parameters<typeof read>[0], id?: string) => {
        const result = await read(route, id);
        if (route === "quota" && result.kind === "data") edit(result.data as Quota);
        return result;
      }) as typeof source.read);
    }
    return source;
  };
  const list = (view: View) => view.getByTestId("settings-remaining");
  const read = (view: View): Row[] => within(list(view)).queryAllByTestId("service-quota").map((row) => [
    row.querySelector(".title")!.textContent!, row.querySelector(".settings-value")!.textContent!, row.querySelector("progress")?.value ?? null,
    ...[...row.querySelectorAll('[data-testid="quota-account"]')].map((line) => [...line.children].map((part) => part.textContent).join(" ")),
  ]);
  const openAccounts = async (source: SyntheticSource) => {
    const view = await openApp("#/settings/accounts", { source, wide });
    await waitFor(() => expect(view.store.get("quota")).toBeDefined());
    await waitFor(() => expect(view.store.status("settingsModels")).not.toBe("pending"));
    return view;
  };
  const unknown = W.quotaUnknown, none = S.noUsableAccount;

  test.each<[string, Record<string, Account[]>, Row[]]>([
    ["the account with the most left speaks, each by its own lowest limit", { anthropic: [[[20, DAY], [90, 2 * DAY]], [[50, 3 * DAY], [30, DAY]]] }, [["Claude", "가장 적은 한도 · 남은 양 50% · 3일 후", 50]]],
    ["one limit is not called the lowest", { anthropic: [[[28, 3 * HOUR]]] }, [["Claude", "남은 양 72% · 3시간 후", 72]]],
    ["a limit without a reset names none", { anthropic: [[[28]]] }, [["Claude", "남은 양 72%", 72]]],
    ["equal limits of one account take the earliest known reset", { anthropic: [[[60], [60, 2 * DAY], [60, 5 * HOUR]]] }, [["Claude", "가장 적은 한도 · 남은 양 40% · 5시간 후", 40]]],
    ["equal accounts take the earliest known reset", { anthropic: [[[60]], [[60, 2 * DAY]], [[60, 5 * HOUR]]] }, [["Claude", "남은 양 40% · 5시간 후", 40]]],
    ["a used-up account stands below the one with room", { anthropic: [[[100, 2 * DAY]], [[28, 3 * HOUR]]] }, [["Claude", "남은 양 72% · 3시간 후", 72, "계정 1 다 씀 · 2일 후"]]],
    ["every account used up", { anthropic: [[[100, 2 * DAY]], [[100, 5 * HOUR]]] }, [["Claude", "다 씀 · 5시간 후", 0, "계정 1 다 씀 · 2일 후", "계정 2 다 씀 · 5시간 후"]]],
    ["one of several limits used up, on the only account", { anthropic: [[[40, DAY], [100, 5 * HOUR]]] }, [["Claude", "가장 적은 한도 · 다 씀 · 5시간 후", 0]]],
    ["an account is stopped until the last of its used-up limits resets", { anthropic: [[[100, 5 * HOUR], [100, 3 * DAY], [40, 6 * DAY]], [[28]]] }, [["Claude", "남은 양 72%", 72, "계정 1 다 씀 · 3일 후"]]],
    ["a used-up limit without a reset leaves the account without one", { anthropic: [[[100, 5 * HOUR], [100]], [[28]]] }, [["Claude", "남은 양 72%", 72, "계정 1 다 씀"]]],
    ["of used-up accounts the one that is free again first speaks", { anthropic: [[[100, HOUR], [100, 3 * DAY]], [[100, 2 * DAY]]] }, [["Claude", "다 씀 · 2일 후", 0, "계정 1 다 씀 · 3일 후", "계정 2 다 씀 · 2일 후"]]],
    ["a used-up account without a known reset comes last", { anthropic: [[[100, HOUR], [100]], [[100, 2 * DAY]]] }, [["Claude", "다 씀 · 2일 후", 0, "계정 1 다 씀", "계정 2 다 씀 · 2일 후"]]],
    ["the only account keeps its line when it is paused or signed out", { anthropic: ["paused"], openai: ["reauth"] }, [["ChatGPT", none, null, "계정 1 로그인 필요"], ["Claude", none, null, "계정 1 일시 중지됨"]]],
    ["a signed-out account", { anthropic: [[[28]], "reauth"] }, [["Claude", "남은 양 72%", 72, "계정 2 로그인 필요"]]],
    ["a paused account", { anthropic: ["paused", [[28]]] }, [["Claude", "남은 양 72%", 72, "계정 1 일시 중지됨"]]],
    ["only signed-out and paused accounts", { anthropic: ["reauth", "reauth"], openai: ["paused"] }, [["ChatGPT", none, null, "계정 1 일시 중지됨"], ["Claude", none, null, "계정 1 로그인 필요", "계정 2 로그인 필요"]]],
    ["an account the core has nothing of", { anthropic: [[]] }, [["Claude", unknown, null]]],
    ["an account with a five-hour limit only", { anthropic: [[[10, HOUR, true]]] }, [["Claude", unknown, null]]],
    ["an unknown account beside one with room", { anthropic: [[], [[28]]] }, [["Claude", "남은 양 72%", 72, "계정 1 확인 못 함"]]],
    ["an unknown account may have room when the others are used up", { anthropic: [[], [[100, 2 * DAY]]] }, [["Claude", unknown, null, "계정 2 다 씀 · 2일 후"]]],
    ["accounts of one service under several providers, named as elsewhere", { codex: [[[28]]], openai: [[[50]]], "google-antigravity": [[[10]]], google: [[[20]]], xai: [[[30]]], other: [[[40]]] }, [
      ["ChatGPT", "남은 양 72%", 72], ["Grok", "남은 양 70%", 70], ["Gemini", "남은 양 80%", 80], ["Antigravity", "남은 양 90%", 90], ["other", "남은 양 60%", 60]]],
  ])("%s", async (_, services, rows) => {
    const view = await openAccounts(sourceWith(services));
    expect(read(view)).toEqual(rows);
    expect(list(view).innerHTML).not.toContain("secret");
  });

  test.each<[string, (quota: Quota) => void, Row]>([
    ["a limit without a figure", (quota) => { Object.assign(quota.quota![0].accounts[0].windows[0], { left: null }); }, ["Claude", unknown, null]],
    ["a limit without a figure beside a used-up one", (quota) => { Object.assign(quota.quota![0].accounts[0].windows[0], { left: 0 }); Object.assign(quota.quota![0].accounts[0].windows[1], { left: null, resetAt: null }); }, ["Claude", "가장 적은 한도 · 다 씀 · 2일 후", 0]],
    ["unavailable", (quota) => { quota.quota![0].accounts[0].unavailable = true; }, ["Claude", unknown, null]],
    ["an amount below one percent", (quota) => { quota.quota![0].accounts[0].windows[1].left = 0.4; }, ["Claude", "가장 적은 한도 · 남은 양 1% · 2일 후", 0.4]],
    ["a reset that has passed", (quota) => { for (const limit of quota.quota![0].accounts[0].windows) limit.resetAt = at - 60; }, ["Claude", unknown, null]],
    ["paused by its state alone", (quota) => { Object.assign(quota.quota![0].accounts[0], { state: "paused", paused: false }); }, ["Claude", none, null, "계정 1 일시 중지됨"]],
    ["an account the core cannot judge", (quota) => { Object.assign(quota.quota![0].accounts[0], { state: "unknown", paused: false }); }, ["Claude", `${unknown} · 방금 측정 · 가장 적은 한도 · 남은 양 40%`, null]],
    ["an account in a state the app has no word for", (quota) => { Object.assign(quota.quota![0].accounts[0], { state: "resting" }); }, ["Claude", unknown, null]],
    ["paused by its mark alone", (quota) => { quota.quota![0].accounts[0].paused = true; }, ["Claude", none, null, "계정 1 일시 중지됨"]],
    ["an answer with an error", (quota) => { quota.errors = [{ source: "magpie", message: "no answer" }]; }, ["Claude", unknown, null]],
  ])("%s is counted for what it says", async (_, edit, row) => {
    expect(read(await openAccounts(sourceWith({ anthropic: [[[28, 2 * DAY], [60, 2 * DAY]]] }, [], edit)))).toEqual([row]);
  });

  describe("an account whose state is not known", () => {
    type Sent = NonNullable<Quota["quota"]>[number]["accounts"][number];
    /** The first service's account `n` as the core sends it, with `windows` over its own. */
    const send = (quota: Quota, n: number, account: Partial<Sent>, ...windows: Partial<Sent["windows"][number]>[]) => {
      const sent = quota.quota![0].accounts[n];
      Object.assign(sent, account);
      windows.forEach((fields, index) => Object.assign(sent.windows[index], fields));
    };
    const UNREAD = { percent: 0, left: 100, resetAt: null, notReadSince: at - HOUR, readAt: at - 9 * HOUR };
    const show = async (accounts: Account[], edit: (quota: Quota) => void) => {
      const view = await openAccounts(sourceWith({ anthropic: accounts }, [], edit)), [row] = read(view);
      // Neither the warning nor the look of a current amount.
      for (const value of list(view).querySelectorAll(".settings-value")) if (value.textContent!.startsWith(unknown)) expect(value.className).toBe("settings-value is-grey");
      expect(list(view).innerHTML).not.toContain("secret");
      view.unmount();
      return row;
    };

    test("its last amount says when it was measured and that the state now is not known", async () => {
      expect(await show([[[28, 2 * DAY], [60, 2 * DAY]]], (quota) => send(quota, 0, { state: "unknown" }, { readAt: at - 9 * HOUR }, { readAt: at - 7 * HOUR }))).toEqual(["Claude", "확인 못 함 · 7시간 전 측정 · 가장 적은 한도 · 남은 양 40%", null]);
      expect(await show([[[100, 2 * DAY]]], (quota) => send(quota, 0, { state: "unknown" }, { readAt: at - 7 * HOUR }))).toEqual(["Claude", "확인 못 함 · 7시간 전 측정 · 다 씀", null]);
    });

    test("an amount without the time of its reading says that this time is not known", async () => {
      expect(await show([[[28, 2 * DAY]]], (quota) => send(quota, 0, { state: "unknown" }, { readAt: null }))).toEqual(["Claude", "확인 못 함 · 측정 시각 모름 · 남은 양 72%", null]);
    });

    test.each(["ok", "unknown"] as const)("a limit that started again unread shows no amount (state %s)", async (state) => {
      expect(await show([[[0]]], (quota) => send(quota, 0, { state }, UNREAD))).toEqual(["Claude", unknown, null]);
      expect(await show([[[0], [60, 2 * DAY]]], (quota) => send(quota, 0, { state }, UNREAD))).toEqual(["Claude", unknown, null]);
      expect(await show([[[0]], [[60, 2 * DAY]]], (quota) => send(quota, 0, { state }, UNREAD))).toEqual(["Claude", "남은 양 40% · 2일 후", 40, "계정 1 확인 못 함"]);
    });

    test("an account without a measurement shows no amount, beside one that has a last amount too", async () => {
      expect(await show([[]], (quota) => send(quota, 0, { state: "unknown" }))).toEqual(["Claude", unknown, null]);
      expect(await show([[], [[28, 2 * DAY]]], (quota) => { send(quota, 0, { state: "unknown" }); send(quota, 1, { state: "unknown" }, { readAt: at - 7 * HOUR }); })).toEqual(["Claude", unknown, null, "계정 2 확인 못 함 · 7시간 전 측정 · 남은 양 72%"]);
    });

    test.each(["ok", "unknown"] as const)("an amount from before a reset that has passed is not shown (state %s)", async (state) => {
      const before = { resetAt: at - 60, readAt: at - 4 * HOUR };
      expect(await show([[[28, DAY]]], (quota) => send(quota, 0, { state }, before))).toEqual(["Claude", unknown, null]);
      expect(await show([[[100, DAY]]], (quota) => send(quota, 0, { state }, before))).toEqual(["Claude", unknown, null]);
    });

    test("a usable account speaks for the service, and last amounts alone give it none", async () => {
      const last = { readAt: at - 7 * HOUR };
      expect(await show([[[10, 2 * DAY]], [[28, 2 * DAY]]], (quota) => send(quota, 0, { state: "unknown" }, last))).toEqual(["Claude", "남은 양 72% · 2일 후", 72, "계정 1 확인 못 함 · 7시간 전 측정 · 남은 양 90%"]);
      expect(await show([[[10, 2 * DAY]], [[100, 2 * DAY]]], (quota) => send(quota, 0, { state: "unknown" }, last))).toEqual(["Claude", unknown, null, "계정 1 확인 못 함 · 7시간 전 측정 · 남은 양 90%", "계정 2 다 씀 · 2일 후"]);
      expect(await show([[[10, 2 * DAY]], [[28, 2 * DAY]]], (quota) => { send(quota, 0, { state: "unknown" }, last); send(quota, 1, { state: "unknown" }, last); })).toEqual(["Claude", unknown, null, "계정 1 확인 못 함 · 7시간 전 측정 · 남은 양 90%", "계정 2 확인 못 함 · 7시간 전 측정 · 남은 양 72%"]);
    });
  });

  test.each([["behind", 6], ["ahead", -6]])("times count from the core's clock while the device's is hours %s", async (_, hours) => {
    const core = at + hours * HOUR;
    const view = await openAccounts(sourceWith({ anthropic: [[[60, 0]]], openai: [[[60, 0]]], xai: [[[60, 0]]] }, [], (quota) => {
      quota.at = core;
      const [passed, unknownNow, current] = quota.quota!.map(({ accounts }) => accounts[0]);
      passed.windows[0].resetAt = core - HOUR;
      Object.assign(unknownNow, { state: "unknown" }); Object.assign(unknownNow.windows[0], { resetAt: core + DAY, readAt: core - 7 * HOUR });
      current.windows[0].resetAt = core + 2 * HOUR;
    }));
    expect(read(view)).toEqual([["ChatGPT", unknown, null], ["Claude", "확인 못 함 · 7시간 전 측정 · 남은 양 40%", null], ["Grok", "남은 양 40% · 2시간 후", 40]]);
  });

  test("an amount goes when its reset passes while the page is open", async () => {
    const view = await openAccounts(sourceWith({ anthropic: [[[60, 2 * HOUR]]] }));
    expect(read(view)).toEqual([["Claude", "남은 양 40% · 2시간 후", 40]]);
    const now = Date.now.bind(Date);
    vi.spyOn(Date, "now").mockImplementation(() => now() + 3 * HOUR * 1000);
    act(() => view.store.notify());
    expect(read(view)).toEqual([["Claude", unknown, null]]);
    // The core's tag leaves its time out, so the answer to a later read can be that nothing changed.
    vi.spyOn(view.store.source, "read").mockResolvedValue({ kind: "unchanged", at: Math.floor(Date.now() / 1000) });
    await act(() => view.store.invalidate([["quota"]]));
    expect(view.store.source.read).toHaveBeenCalledWith("quota", undefined);
    expect(read(view)).toEqual([["Claude", unknown, null]]);
  });

  test("a service is out while every model of it is, whatever its accounts read, and only by a good read", async () => {
    const services: Record<string, Account[]> = { anthropic: [[[28, 2 * DAY]], [[10, HOUR, true]]], openai: [[[28, 2 * DAY]]] };
    const models = [model("claude", "out_of_quota", 0, 5 * HOUR), model("anthropic", "out_of_quota", 0, 2 * HOUR), model("openai", "out_of_quota", 0, HOUR), model("codex", "ok", 72)];
    const view = await openAccounts(sourceWith(services, models));
    expect(read(view)).toEqual([["ChatGPT", "남은 양 72% · 2일 후", 72], ["Claude", "다 씀", null, "계정 2 확인 못 함"]]);
    expect(list(view).textContent).not.toMatch(/[25]시간 후/);
    view.unmount();
    // Only a limit that /quota itself reports as used up has a reset to show.
    const reported = await openAccounts(sourceWith({ anthropic: [[[100, 2 * DAY]]], google: [[[10, HOUR, true]]] }, [model("anthropic", "out_of_quota", 0, 5 * HOUR), model("google", "out_of_quota", 0, 5 * HOUR)]));
    expect(read(reported)).toEqual([["Claude", "다 씀 · 2일 후", 0], ["Gemini", "다 씀", null]]);
    reported.unmount();
    const source = sourceWith(services, models);
    failReads(source, "settingsModels", { kind: "failed", offline: false, at: 1 });
    expect(read(await openAccounts(source))).toEqual([["ChatGPT", "남은 양 72% · 2일 후", 72], ["Claude", "남은 양 72% · 2일 후", 72, "계정 2 확인 못 함"]]);
  });

  const before = "확인 못 함 · 7시간 전 측정 · 다 씀", fiveHour: Account = [[28, 2 * DAY], [100, HOUR, true]];
  type Service = NonNullable<Quota["quota"]>[number];
  const unknownNow = ({ accounts }: Service, n = 0) => { accounts[n].state = "unknown"; accounts[n].windows[0].readAt = at - 7 * HOUR; };
  test.each<[string, Account[], (service: Service) => void, Row]>([
    ["an unknown account used up at its last reading", [[[100, 2 * DAY]]], (service) => unknownNow(service), ["Claude", before, null]],
    ["two of them", [[[100, 2 * DAY]], [[100, 2 * DAY]]], (service) => { unknownNow(service, 0); unknownNow(service, 1); }, ["Claude", unknown, null, `계정 1 ${before}`, `계정 2 ${before}`]],
    ["an unknown account whose reset has passed", [[[100, 2 * DAY]]], (service) => { unknownNow(service); service.accounts[0].windows[0].resetAt = at - 60; }, ["Claude", unknown, null]],
    ["an account in order whose reset has passed", [[[100, 2 * DAY]]], ({ accounts }) => { accounts[0].windows[0].resetAt = at - 60; }, ["Claude", unknown, null]],
    ["a five-hour limit whose reset has passed", [fiveHour], ({ accounts }) => { accounts[0].shortWindows[0].resetAt = at - 60; }, ["Claude", unknown, null]],
    ["an unknown account beside a five-hour limit in force", [[[100, 2 * DAY]], fiveHour], (service) => unknownNow(service), ["Claude", unknown, null, `계정 1 ${before}`]],
    ["a five-hour limit in force beside a paused account", ["paused", fiveHour], () => {}, ["Claude", "다 씀", null, "계정 1 일시 중지됨"]],
    ["a five-hour limit in force beside a signed-out account", ["reauth", fiveHour], () => {}, ["Claude", "다 씀", null, "계정 1 로그인 필요"]],
    ["a used-up five-hour limit without a reset", [[[28, 2 * DAY], [100, undefined, true]]], () => {}, ["Claude", "다 씀", null]],
    ["a passed limit beside one still used up, and another account stopped", [[[100, 2 * DAY], [100, HOUR, true]], fiveHour], ({ accounts }) => { accounts[0].shortWindows[0].resetAt = at - 60; }, ["Claude", "다 씀", null, "계정 1 다 씀 · 2일 후"]],
    ["only a paused account, used up at its last reading", [[[100, 2 * DAY]]], ({ accounts }) => { accounts[0].state = "paused"; }, ["Claude", none, null, "계정 1 일시 중지됨"]],
    ["only a signed-out account, used up at its last reading", [[[100, 2 * DAY]]], ({ accounts }) => { accounts[0].state = "reauth"; }, ["Claude", none, null, "계정 1 로그인 필요"]],
  ])("models out of quota tell nothing newer than the reading they come from: %s", async (_, accounts, edit, row) => {
    const view = await openAccounts(sourceWith({ anthropic: accounts }, [model("anthropic", "out_of_quota", 0, 2 * DAY)], (quota) => edit(quota.quota![0])));
    expect(read(view)).toEqual([row]);
    expect(list(view).querySelector(".settings-value")!.classList.contains("is-red")).toBe(row[1] === "다 씀");
  });

  test("a service without an account whose models are all out is used up", async () => {
    expect(read(await openAccounts(sourceWith({ anthropic: [[[28]]] }, [model("xai", "out_of_quota", 0, DAY)])))).toEqual([["Claude", "남은 양 72%", 72], ["Grok", "다 씀", null]]);
  });

  test("a failed read of the accounts does not turn an old reading into a stop now", async () => {
    const source = sourceWith({ anthropic: [[[100, 2 * DAY]]] }, [model("anthropic", "out_of_quota", 0, 2 * DAY)], (quota) => unknownNow(quota.quota![0])), view = await openAccounts(source);
    expect(read(view)).toEqual([["Claude", before, null]]);
    failReads(source, "quota", { kind: "failed", offline: false, at: 1 });
    await act(async () => { await view.store.invalidate([["quota"]]); });
    await waitFor(() => expect(view.store.status("quota")).toBe("failed"));
    expect(read(view)).toEqual([["Claude", unknown, null]]);
    expect(list(view).querySelector(".settings-value")!.className).toBe("settings-value is-grey");
  });

  test("models read before a failed read claim nothing", async () => {
    const source = sourceWith({ anthropic: [[[28, 2 * DAY]]] }, [model("anthropic", "out_of_quota", 0, 5 * HOUR)]), view = await openAccounts(source);
    expect(read(view)).toEqual([["Claude", "다 씀", null]]);
    failReads(source, "settingsModels", { kind: "failed", offline: false, at: 1 });
    await act(async () => { await view.store.invalidate([["settingsModels"]]); });
    await waitFor(() => expect(view.store.status("settingsModels")).toBe("failed"));
    expect(read(view)).toEqual([["Claude", "남은 양 72% · 2일 후", 72]]);
  });

  test("an account the core calls ok is never said to be fine or connected, on the page, in a label or in the index", async () => {
    const services: Record<string, Account[]> = { anthropic: [[[28]], []], openai: [[[10, HOUR, true]]] }, fine = /정상|연결|사용 중|사용 가능|문제 없음|\bok\b/i;
    const view = await openAccounts(sourceWith(services));
    expect(read(view)).toEqual([["ChatGPT", unknown, null], ["Claude", "남은 양 72%", 72, "계정 2 확인 못 함"]]);
    expect(list(view).innerHTML).not.toMatch(fine);
    view.unmount();
    const index = await openApp("#/settings", { source: sourceWith(services), wide });
    await waitFor(() => expect(index.getByTestId("index-accounts").textContent).toBe(`${S.accounts}ChatGPT, Claude`));
    expect(index.getByTestId("index-accounts").innerHTML).not.toMatch(fine);
  });

  test("a known service without an account is shown, as not known, only when a model of it is listed", async () => {
    const listed = await openAccounts(sourceWith({ anthropic: [[[28]]] }, [model("xai", "no_account"), model("other", "no_account")]));
    expect(read(listed)).toEqual([["Claude", "남은 양 72%", 72], ["Grok", unknown, null]]);
    listed.unmount();
    expect(read(await openAccounts(sourceWith({ anthropic: [[[28]]] })))).toEqual([["Claude", "남은 양 72%", 72]]);
  });

  test("no service at all is empty only by two good reads", async () => {
    const view = await openAccounts(sourceWith({}));
    await waitFor(() => expect(list(view).textContent).toBe(`${S.remaining}${W.empty}`));
    view.unmount();
    const source = sourceWith({});
    failReads(source, "settingsModels", { kind: "failed", offline: false, at: 1 });
    const unread = await openAccounts(source);
    await waitFor(() => expect(list(unread).textContent).toBe(`${S.remaining}${W.readFailed()}`));
  });

  test("a gateway the core could not read is a failed read, on the page and on its row", async () => {
    const accounts = await openAccounts(makeSrc("models-down"));
    expect(list(accounts).textContent).toBe(`${S.remaining}${W.readFailed()}`);
    accounts.unmount();
    const index = await openApp("#/settings", { source: makeSrc("models-down"), wide });
    await waitFor(() => expect(index.store.get("quota")).toBeDefined());
    expect(index.getByTestId("index-accounts").textContent).toBe(`${S.accounts}${W.readFailed()}`);
    index.unmount();
    const refused = makeSrc();
    failReads(refused, "quota", { kind: "failed", offline: false, at: 1 });
    const unread = await openApp("#/settings", { source: refused, wide });
    await waitFor(() => expect(unread.getByTestId("index-accounts").textContent).toBe(`${S.accounts}${W.readFailed()}`));
  });

  test("a failed read shows no amount, with a copy read before and without one", async () => {
    const source = makeSrc(), view = await openAccounts(source);
    await waitFor(() => expect(read(view)[1][2]).toBe(40));
    failReads(source, "quota", { kind: "failed", offline: false, at: 1 });
    await act(async () => { await view.store.invalidate([["quota"]]); });
    await waitFor(() => expect(read(view)[1]).toEqual(["Claude", unknown, null]));
    view.unmount();
    const refused = makeSrc();
    failReads(refused, "quota", { kind: "failed", offline: false, at: 1 });
    const unread = await openApp("#/settings/accounts", { source: refused, wide });
    await waitFor(() => expect(list(unread).textContent).toBe(`${S.remaining}${W.readFailed()}`));
  });

  test.each(["quota", "settingsModels"])("the page stands while %s is still being read", async (slow) => {
    const source = makeSrc(), read1 = source.read.bind(source), gate = openGate();
    vi.spyOn(source, "read").mockImplementation((async (route: Parameters<typeof read1>[0], id?: string) => { if (route === slow) await gate.promise; return read1(route, id); }) as typeof source.read);
    const view = await openApp("#/settings/accounts", { source, wide }), other = slow === "quota" ? "settingsModels" : "quota";
    await waitFor(() => expect(view.store.status(other)).toBe("ok"));
    await waitFor(() => (slow === "quota" ? expect(list(view).textContent).toBe(`${S.remaining}${W.loading}`) : expect(read(view).map(([name]) => name)).toEqual(["ChatGPT", "Claude"])));
    await act(async () => { gate.open(); });
    await waitFor(() => expect(read(view)).toHaveLength(2));
  });

  test("it has a page of its own, first in its group, and the advanced page no longer holds it", async () => {
    const view = await openApp("#/settings", { source: makeSrc(), wide }), group = view.getByTestId("index-accounts").closest("section")!;
    expect([...group.querySelectorAll("a")].map((link) => link.getAttribute("href"))[0]).toBe("#/settings/accounts");
    await waitFor(() => expect(view.getByTestId("index-accounts").textContent).toBe(`${S.accounts}ChatGPT, Claude`));
    fireEvent.click(within(view.getByTestId("index-accounts")).getByRole("link"));
    await waitFor(() => expect(read(view).map(([name]) => name)).toEqual(["ChatGPT", "Claude"]));
    view.unmount();
    const advanced = await openApp("#/settings/advanced", { source: makeSrc(), wide });
    await advanced.findAllByTestId("runner-access");
    await waitFor(() => expect(advanced.store.status("quota")).toBe("ok"));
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
  const locked = ["alerts", "agents", "language", "accounts", "usage", "connections", "devices", "history", "advanced"].filter((page) => view.getByTestId(`index-${page}`).classList.contains("is-read-only"));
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
