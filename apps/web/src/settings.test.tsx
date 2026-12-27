import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { SettingsView, Settings, SettingsAuditLine, SettingsWritten } from "../../client/src/api/client";
import { SettingsEdits } from "./ui/settings-edits";
import { App } from "./app";
import { HttpSource } from "../../client/src/data/http-source";
import type { WriteResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { changesLine, parseModel, WORK_KINDS, workKinds } from "../../client/src/model/settings";
import { currentSettings, modelsView, revisionOf } from "./data/synthetic-settings";
import { openGate, setWide, typeText } from "./test/helpers";
import { KIND_TITLE, W } from "../../client/src/words";

const makeSrc = (settings: SettingsScript | null = null) => new SyntheticSource({ now: Math.floor(Date.now() / 1000), settings });
const again = (s: SyntheticSource) => new SyntheticSource({ scene: s.scene });
const switchOf = (view: ReturnType<typeof render>, label: string) => view.getByRole("switch", { name: label });

async function openSet(hash: string, opts: { wide?: boolean; source?: SyntheticSource } = {}) {
  setWide(opts.wide ?? false);
  window.history.replaceState(null, "", `/app/${hash}`);
  const synthetic = opts.source ?? makeSrc();
  const view = render(<App store={new Store(synthetic)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  await waitFor(() => expect(view.container.querySelector("[data-testid=screen-settings], [data-testid=setting-page] .rows, [data-testid=setting-page] form, [data-testid=setting-page] [data-testid=push-row], [data-testid=device-page] .rows")).not.toBeNull());
  return { view, synthetic };
}

async function go(view: ReturnType<typeof render>, page: string) {
  window.location.hash = `#/settings/${page}`;
  await waitFor(() => expect(view.getByTestId("setting-page").dataset.page).toBe(page));
}
const titles = (rows: Iterable<Element>) => Array.from(rows, (row) => row.querySelector(".title")?.textContent);
const nowOn = (view: ReturnType<typeof render>, page: string) => view.getByTestId(`index-${page}`).querySelector(".sub")?.textContent;
const historyOf = (view: ReturnType<typeof render>) => view.getAllByTestId("history-row").map((row: Element) => [".title", ".sub"].map((part) => row.querySelector(part)?.textContent));
const rulesIn = (view: ReturnType<typeof render>) => titles(view.getByTestId("settings-rules").querySelectorAll("[data-testid=rule], [data-testid=rule-other]"));

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("settings screen, controls, concurrency, readonly and history summary", () => {
  test.each(["waiting", "done"] as const)("current work skips a stopped goal when the other goal is %s", async state => {
    const source = makeSrc();
    source.scene.rows.find(row => row.id === "k-101")!.state = "stopped";
    source.scene.rows.find(row => row.id === "G4")!.state = state;
    const { view } = await openSet("#/settings/agents", { source });
    const doing = view.getByTestId("settings-doing").textContent;
    expect(doing).not.toContain("릴리스 노트 정리");
    expect(doing?.includes("온보딩 문서 갱신")).toBe(state === "waiting");
    expect(doing?.includes("Pesk")).toBe(state === "waiting");
  });

  test("groups order, counts, history lines, toggles, steppers, readonly device and runner pages", async () => {
    const { view } = await openSet("#/settings");
    const scr = view.getByTestId("screen-settings");
    expect([...scr.children].map((c) => c.className)).toEqual(["settings-groups"]);
    expect([...scr.querySelectorAll("section")].map((group) => [group.querySelector("h2")?.textContent, ...Array.from(group.querySelectorAll("a"), (link) => link.getAttribute("href"))])).toEqual([
      [W.settingsUse, "#/settings/alerts", "#/settings/agents", "#/settings/language"],
      [W.settingsData, "#/settings/accounts", "#/settings/usage", "#/settings/connections"],
      [W.settingsManage, "#/settings/devices", "#/nodes", "#/settings/history", "#/settings/advanced"],
    ]);
    // The computers that work are nodes, counted on their own row. Devices names what the person carries.
    expect(["accounts", "devices", "nodes", "history", "advanced"].map((page) => nowOn(view, page))).toEqual(["ChatGPT, Claude", "나침반", "3대", "모래톱 동시 작업 2 외 1개", "배정 규칙 2개"]);
    expect([scr.dataset.revision, view.queryByTestId("read-only"), view.container.querySelector(".settings-foot")]).toEqual(["r3", null, null]);
    await go(view, "advanced");
    expect(within(view.getByTestId("settings-defaults")).getAllByTestId("row").map((r) => r.textContent)).toEqual([`${W.defaultRunner}Claude Code`]);
    expect(view.queryAllByTestId("service-quota")).toEqual([]);
    expect(within(view.getByTestId("settings-work")).getAllByTestId("row").map((r) => r.textContent)).toEqual(WORK_KINDS.map((k) => `${KIND_TITLE[k]}${W.wordmark}`));
    expect(view.queryByRole("switch", { name: `Claude Code ${W.turnOn}` })).toBeNull();
    expect(rulesIn(view)).toEqual(["1. 문서 → Codex", "2. 급함 · S → dsh", "그 외 → Claude Code"]);
    await go(view, "devices");
    expect(within(view.getByTestId("devices-work")).getAllByTestId("row").map((r) => r.textContent)).toEqual(["모래톱연결됨", "솔방울연결됨 · 탐색 실패", "물레방아연결 끊김 · 글결 실패"]);
    expect(within(view.getByTestId("devices-files")).getByTestId("row").textContent).toBe("징검돌연결됨");
    expect(view.getByTestId("setting-page").textContent).not.toContain("입찰");
    await go(view, "history");
    await waitFor(() => expect(historyOf(view)).toEqual([
      ["모래톱 동시 작업 2 외 1개", expect.stringMatching(/^\d+월 \d+일 \d\d:\d\d · 바깥 편집$/)],
      [`Codex ${W.effort} 보통`, expect.stringMatching(/ · 앱 · 나침반$/)],
      ["모래톱 추가 외 9개", expect.stringMatching(/ · CLI$/)],
    ]));
    expect(view.getByTestId("rollback").hasAttribute("disabled")).toBe(false);
    view.unmount();

    const vTog = await openSet("#/settings/devices");
    const patchTog = vi.spyOn(vTog.synthetic, "patchSettings");
    fireEvent.click(switchOf(vTog.view, "솔방울 켜기"));
    expect(switchOf(vTog.view, "솔방울 켜기").getAttribute("aria-checked")).toBe("false");
    await waitFor(() => expect(vTog.view.getByTestId("setting-page").dataset.revision).toBe("r4"));
    expect(patchTog).toHaveBeenCalledExactlyOnceWith({ devices: { nodes: { "솔방울": { off: true } } } }, "r3");
    expect(vTog.synthetic.scene.settings.revisions[4].devices?.nodes?.["솔방울"].off).toBe(true);
    await go(vTog.view, "history");
    await waitFor(() => expect(historyOf(vTog.view)[0]).toEqual(["솔방울 끔", expect.stringMatching(/ · 앱 · 나침반$/)]));
    await go(vTog.view, "devices");
    fireEvent.click(switchOf(vTog.view, "솔방울 켜기"));
    await waitFor(() => expect(vTog.view.getByTestId("setting-page").dataset.revision).toBe("r5"));
    expect(vTog.synthetic.scene.settings.revisions[5].devices?.nodes?.["솔방울"]).not.toHaveProperty("off");
    vTog.view.unmount();

    const vStep = await openSet("#/settings/device/모래톱");
    const pStep = vi.spyOn(vStep.synthetic, "patchSettings");
    expect(vStep.view.getByTestId("device-page").textContent).not.toMatch(/입찰|지정/);
    fireEvent.click(vStep.view.getByRole("button", { name: "동시 작업 늘리기" }));
    expect(vStep.view.getByTestId("stepper-value").textContent).toBe("3");
    await waitFor(() => expect(vStep.synthetic.scene.settings.revisions).toHaveLength(5));
    expect(pStep).toHaveBeenCalledWith({ devices: { nodes: { "모래톱": { cap: 3 } } } }, expect.any(String));
    fireEvent.click(switchOf(vStep.view, W.repoWork));
    await waitFor(() => expect(vStep.synthetic.scene.settings.revisions).toHaveLength(6));
    fireEvent.click(switchOf(vStep.view, W.fastMachine));
    await waitFor(() => expect(vStep.synthetic.scene.settings.revisions).toHaveLength(7));
    expect(vStep.synthetic.settingsWrites.map((w) => w.ifMatch)).toEqual(["r3", "r4", "r5"]);
    vStep.view.unmount();

    const vFile = await openSet("#/settings/device/징검돌");
    const pFile = vi.spyOn(vFile.synthetic, "patchSettings");
    fireEvent.click(vFile.view.getByRole("button", { name: "동시 작업 늘리기" }));
    await waitFor(() => expect(pFile).toHaveBeenCalledWith({ devices: { nodes: { "징검돌": { named_cap: 2 } } } }, expect.any(String)));
    vFile.view.unmount();

    const noDev = makeSrc();
    delete noDev.scene.settings.revisions[3].devices;
    const m0 = noDev.scene.devices.nodes[0];
    noDev.scene.devices.nodes.splice(0, noDev.scene.devices.nodes.length, { ...m0, name: "물레방아", joined: true }, { ...m0, name: "솔방울", joined: false, seenAt: null });
    const vNoDev = (await openSet("#/settings/devices", { source: noDev })).view;
    expect(within(vNoDev.getByTestId("devices-work")).getAllByTestId("row").map((r) => r.textContent)).toEqual(["물레방아연결됨"]);
    expect(vNoDev.getByTestId("setting-page").textContent).not.toContain("솔방울");
    vNoDev.unmount();

    const vMine = await openSet("#/settings/devices");
    expect(within(vMine.view.getByTestId("devices-mine")).getByTestId("row").textContent).toBe("나침반상태만 보기");
    expect(vMine.view.getByTestId("devices-mine").querySelector("a, button, [role=switch]")).toBeNull();
    vMine.view.unmount();
    const vComp = await openSet("#/settings/device/나침반", { source: again(vMine.synthetic) });
    expect(vComp.view.getByTestId("device-page").querySelector("button, [role=switch]")).toBeNull();
    expect(vComp.view.getByTestId("device-page").textContent).toContain(W.statusOnly);
  });

  test("each thinking choice keeps the same usable model, including legacy off", async () => {
    const { view, synthetic } = await openSet("#/settings/runner/claude/effort");
    const settings = synthetic.scene.settings;
    const model = { provider: "anthropic", id: "model-a" };
    for (const suffix of ["none", "off"]) {
      expect(parseModel(`anthropic/model-a:${suffix}`, {})).toEqual({ ...model, effort: "none" });
    }
    for (const [effort, name] of Object.entries(W.effortWord)) {
      const radio = view.getByRole("radio", { name });
      fireEvent.click(radio);
      await waitFor(() => expect(radio.getAttribute("aria-checked")).toBe("true"));
      await waitFor(() => {
        const saved = currentSettings(settings);
        expect(parseModel(saved.worker?.runners?.claude.model, saved)).toEqual({ ...model, effort });
      });
      expect(modelsView(settings, 0).runners.find((r) => r.name === "claude")).toMatchObject({ usable: true, warning: null });
    }
  });

  test("pickers (effort, access, default-runner) and opaque runner title", async () => {
    const vEff = await openSet("#/settings/runner/claude/effort", { source: makeSrc() });
    expect(vEff.view.getAllByRole("radio").map((c) => c.textContent)).toEqual(["없음", "최소", "낮음", "보통", "높음", "매우 높음", "최대"]);
    const pEff = vi.spyOn(vEff.synthetic, "patchSettings");
    fireEvent.click(vEff.view.getByRole("radio", { name: "낮음" }));
    await waitFor(() => expect(pEff).toHaveBeenLastCalledWith({ worker: { runners: { claude: { model: "anthropic/model-a:low" } } } }, expect.any(String)));
    vEff.view.unmount();

    const vAcc = await openSet("#/settings/runner/dsh", { source: again(vEff.synthetic) });
    const access = within(vAcc.view.getByTestId("runner-access")).getByRole<HTMLSelectElement>("combobox", { name: `dsh ${W.access}` });
    expect([...access.options].filter((option) => !option.disabled).map((option) => option.text)).toEqual(["읽기만", "작업 폴더 쓰기", "전체"]);
    fireEvent.change(access, { target: { value: "workspace-write" } });
    await waitFor(() => expect(vAcc.synthetic.scene.settings.revisions[5].worker?.runners?.dsh.access).toBe("workspace-write"));
    vAcc.view.unmount();

    const sDef = makeSrc();
    sDef.scene.settings.revisions[3].worker!.runners!.dsh.on = false;
    const vDef = await openSet("#/settings/default-runner", { source: sDef });
    expect(titles(vDef.view.getAllByRole("radio"))).toEqual(["LINA", "Claude Code", "Codex"]);
    const pDef = vi.spyOn(sDef, "patchSettings");
    fireEvent.click(vDef.view.getByRole("radio", { name: "Codex · ChatGPT" }));
    await waitFor(() => expect(pDef).toHaveBeenCalledWith({ worker: { default_runner: "codex" } }, expect.any(String)));
    vDef.view.unmount();

    const vRun = (await openSet("#/settings/runner/codex")).view;
    expect(vRun.getByTestId("screen-title").textContent).toBe("Codex");
    expect([vRun.queryByTestId("argv"), vRun.getByTestId("setting-page").textContent?.match(/codex|exec/)]).toEqual([null, null]);
  });

  test("stale 412 toast, concurrent queue drop, 422 revert, 429 halt, routing CRUD/edit mode and rollback sheet", async () => {
    const vStale = await openSet("#/settings/devices", { source: makeSrc("stale") });
    fireEvent.click(switchOf(vStale.view, "모래톱 켜기"));
    await waitFor(() => expect(vStale.view.getByTestId("toast").textContent).toBe(W.settingsStale));
    expect(vStale.view.getByTestId("toast").querySelector("button")).toBeNull();
    await waitFor(() => expect(vStale.view.getByTestId("setting-page").dataset.revision).toBe("r4"));
    expect(switchOf(vStale.view, "모래톱 켜기").getAttribute("aria-checked")).toBe("true");
    fireEvent.click(switchOf(vStale.view, "모래톱 켜기"));
    await waitFor(() => expect(vStale.view.getByTestId("setting-page").dataset.revision).toBe("r5"));
    vStale.view.unmount();

    const vRace = await openSet("#/settings/advanced");
    const send = vRace.synthetic.patchSettings.bind(vRace.synthetic);
    const elsewhere = again(vRace.synthetic);
    const pRace = vi.spyOn(vRace.synthetic, "patchSettings").mockImplementation(async (b, rev) => {
      const res = await send(b, rev);
      if (pRace.mock.calls.length === 1) elsewhere.settingsWrittenElsewhere("솔방울");
      return res;
    });
    fireEvent.click(vRace.view.getByRole("button", { name: "급함 · S → dsh 위로" }));
    fireEvent.click(vRace.view.getByRole("button", { name: "급함 · S → dsh 삭제" }));
    await waitFor(() => expect(vRace.view.getByTestId("toast").textContent).toBe(W.settingsStale));
    await waitFor(() => expect(vRace.view.getByTestId("setting-page").dataset.revision).toBe("r5"));
    expect(pRace).toHaveBeenCalledOnce();
    expect(rulesIn(vRace.view)).toEqual(["1. 급함 · S → dsh", "2. 문서 → Codex", "그 외 → Claude Code"]);
    vRace.view.unmount();

    const v422 = await openSet("#/settings/runner/claude");
    fireEvent.click(switchOf(v422.view, "Claude Code 켜기"));
    await waitFor(() => expect(v422.view.getByTestId("write-error").textContent).toBe("worker.default_runner: runner 'claude' is off"));
    expect(switchOf(v422.view, "Claude Code 켜기").getAttribute("aria-checked")).toBe("true");
    expect(revisionOf(v422.synthetic.scene.settings).id).toBe("r3");
    v422.view.unmount();

    const v429 = await openSet("#/settings/advanced");
    let ans429: (r: WriteResult<SettingsWritten>) => void = () => {};
    const p429 = vi.spyOn(v429.synthetic, "patchSettings").mockImplementationOnce(() => new Promise((r) => (ans429 = r)));
    fireEvent.click(v429.view.getByRole("button", { name: "문서 → Codex 삭제" }));
    await waitFor(() => expect(v429.view.queryByRole("button", { name: "문서 → Codex 삭제" })).toBeNull());
    fireEvent.click(v429.view.getByRole("button", { name: "급함 · S → dsh 삭제" }));
    ans429({ ok: false, status: 429, detail: null });
    await waitFor(() => expect(rulesIn(v429.view)).toEqual(["1. 문서 → Codex", "2. 급함 · S → dsh", "그 외 → Claude Code"]));
    expect(p429).toHaveBeenCalledOnce();
    expect(v429.view.getAllByTestId("write-error").map((l) => l.textContent)).toEqual([W.errTooMany]);
    v429.view.unmount();

    const vRule = await openSet("#/settings/advanced");
    expect(vRule.view.queryByRole("button", { name: "문서 → Codex 위로" })).toBeNull();
    fireEvent.click(vRule.view.getByRole("button", { name: "급함 · S → dsh 위로" }));
    await waitFor(() => expect(vRule.synthetic.scene.settings.revisions).toHaveLength(5));
    fireEvent.click(vRule.view.getByRole("button", { name: "급함 · S → dsh 삭제" }));
    await waitFor(() => expect(vRule.synthetic.scene.settings.revisions).toHaveLength(6));
    expect(vRule.synthetic.scene.settings.revisions[5].worker?.routing).toEqual([{ name: "docs", when: { labels_any: ["문서"] }, runner: "codex" }]);
    vRule.view.unmount();

    const vNew = await openSet("#/settings/advanced", { source: again(vRule.synthetic) });
    const form = within(vNew.view.getByTestId("rule-form"));
    expect(vNew.view.getByTestId("rule-save")).toHaveProperty("disabled", true);
    typeText(form.getByRole("textbox", { name: W.ruleLabel }) as HTMLInputElement, "검토");
    fireEvent.change(form.getByRole("combobox", { name: W.ruleSize }), { target: { value: "M" } });
    fireEvent.change(form.getByRole("combobox", { name: W.runner }), { target: { value: "dsh" } });
    fireEvent.click(vNew.view.getByTestId("rule-save"));
    await waitFor(() => expect(vNew.synthetic.scene.settings.revisions).toHaveLength(7));
    expect(vNew.synthetic.scene.settings.revisions[6].worker?.routing?.at(-1)).toEqual({ name: "rule-2", when: { labels_any: ["검토"], size: ["M"] }, runner: "dsh" });
    expect([rulesIn(vNew.view)[1], form.getByRole<HTMLInputElement>("textbox", { name: W.ruleLabel }).value, form.getByRole<HTMLSelectElement>("combobox", { name: W.ruleSize }).value]).toEqual(["2. 검토 · M → dsh", "", ""]);
    vNew.view.unmount();

    for (const wide of [false, true]) {
      const vAlways = await openSet("#/settings/advanced", { wide });
      const controls = () => within(vAlways.view.getByTestId("settings-rules")).getAllByRole("button").map((button) => [button.textContent, button.getAttribute("aria-label")]);
      const shown = [[W.delete, "문서 → Codex 삭제"], [W.up, "급함 · S → dsh 위로"], [W.delete, "급함 · S → dsh 삭제"]];
      expect(controls()).toEqual(shown);
      await go(vAlways.view, "runner/codex");
      window.location.hash = "#/settings";
      await waitFor(() => expect(vAlways.view.getByTestId("screen-settings")).toBeTruthy());
      window.location.hash = "#/todos";
      await waitFor(() => expect(vAlways.view.queryByTestId("screen-settings")).toBeNull());
      await go(vAlways.view, "advanced");
      expect(controls()).toEqual(shown);
      vAlways.view.unmount();
    }

    const vRb = await openSet("#/settings/history");
    const rbSpy = vi.spyOn(vRb.synthetic, "rollbackSettings");
    fireEvent.click(vRb.view.getByTestId("rollback"));
    expect([vRb.view.getByTestId("rollback-question").getAttribute("role"), vRb.view.getByTestId("rollback-question").textContent?.includes(W.rollbackQuestion)]).toEqual(["alertdialog", true]);
    expect(document.activeElement).toBe(vRb.view.getByTestId("rollback-cancel"));
    fireEvent.click(vRb.view.getByTestId("rollback-cancel"));
    expect(rbSpy).not.toHaveBeenCalled();
    fireEvent.click(vRb.view.getByTestId("rollback"));
    fireEvent.keyDown(document, { key: "Escape" });
    expect([vRb.view.queryByTestId("rollback-question"), document.activeElement]).toEqual([null, vRb.view.getByTestId("rollback")]);
    expect(rbSpy).not.toHaveBeenCalled();
    fireEvent.click(vRb.view.getByTestId("rollback"));
    expect(vRb.view.getByTestId("rollback-confirm").textContent).toBe("되돌리기");
    fireEvent.click(vRb.view.getByTestId("rollback-confirm"));
    await waitFor(() => expect(vRb.view.getByTestId("setting-page").dataset.revision).toBe("r4"));
    expect(vRb.synthetic.scene.settings.revisions[4]).toEqual(vRb.synthetic.scene.settings.revisions[2]);
    expect(vRb.synthetic.scene.settings.history[3]).toMatchObject({ rev: "r4", base: "r3", rollback_of: "r3", by: { kind: "rollback" } });
    await waitFor(() => expect(historyOf(vRb.view)[0][1]).toMatch(/ · 되돌리기 · 나침반$/));
  });

  test("readonly mode, empty settings defaults, models-down staleness, live SSE updates, wide crumb & history lines", async () => {
    const sRo = makeSrc("readonly");
    const vRo = await openSet("#/settings", { source: sRo });
    expect([vRo.view.getByTestId("read-only").textContent, vRo.view.queryByRole("switch")]).toEqual([W.settingsReadOnly, null]);
    expect([...vRo.view.getByTestId("screen-settings").querySelectorAll("button")].every((c) => c.disabled)).toBe(true);
    vRo.view.unmount();
    for (const wide of [false, true]) {
      for (const page of ["default-runner", "runner/codex/effort", "runner/codex", "device/모래톱", "devices", "alerts", "advanced", "history"]) {
        const { view } = await openSet(`#/settings/${page}`, { source: again(sRo), wide });
        const scopes = [...view.queryAllByTestId("setting-page"), ...view.queryAllByTestId("device-page")];
        await waitFor(() => expect(scopes.at(-1)?.querySelector(".rows, .empty, form, [data-testid=push-row]")).not.toBeNull());
        expect(scopes.map((s) => s.dataset.page)).toContain(page);
        expect(scopes.flatMap((s) => [...s.querySelectorAll<HTMLButtonElement | HTMLInputElement>("button, input, select, textarea")]).filter((c) => !c.disabled && !c.matches(".settings-copy"))).toEqual([]);
        expect([view.queryByTestId("rule-form"), view.queryByTestId("rollback")]).toEqual([null, null]);
        view.unmount();
      }
    }
    expect(sRo.settingsWrites).toEqual([]);

    const vEmpty = (await openSet("#/settings", { source: makeSrc("empty") })).view;
    expect(vEmpty.getByTestId("screen-settings").dataset.revision).toBe("r0");
    await go(vEmpty, "advanced");
    expect(vEmpty.getByTestId("settings-defaults").textContent).toContain(`${W.defaultRunner}LINA`);
    expect(rulesIn(vEmpty)).toEqual(["그 외 → LINA"]);
    expect(within(vEmpty.getByTestId("settings-work")).getAllByTestId("row").map((r) => r.textContent)).toEqual(WORK_KINDS.map((k) => `${KIND_TITLE[k]}${W.wordmark}`));
    await go(vEmpty, "history");
    expect(vEmpty.getByTestId("rollback").hasAttribute("disabled")).toBe(true);
    vEmpty.unmount();

    const vCl = await openSet("#/settings/runner/lina-engine", { source: makeSrc("empty") });
    const pCl = vi.spyOn(vCl.synthetic, "patchSettings");
    fireEvent.change(within(vCl.view.getByTestId("runner-access")).getByRole("combobox"), { target: { value: "full" } });
    await waitFor(() => expect(pCl).toHaveBeenCalledWith({ worker: { runners: { "lina-engine": { type: "lina-engine", access: "full" } } } }, expect.any(String)));
    vCl.view.unmount();

    const sDown = makeSrc("models-down");
    const lineDown = /^모델 상태 읽기 실패 · \d\d:\d\d 기준$/;
    const vDown = (await openSet("#/settings", { source: sDown })).view;
    await waitFor(() => expect(vDown.getByTestId("models-stale").textContent).toMatch(lineDown));
    expect(vDown.queryByTestId("settings-warnings")).toBeNull();
    vDown.unmount();
    const vLeft = (await openSet("#/settings/accounts", { source: again(sDown) })).view;
    await waitFor(() => expect(vLeft.getByTestId("models-stale").textContent).toMatch(lineDown));
    expect([vLeft.getByTestId("settings-remaining").textContent, vLeft.queryAllByTestId("service-quota")]).toEqual([`남은 양${W.readFailed()}`, []]);
    vLeft.unmount();

    const sLive = makeSrc();
    const vLive = await openSet("#/settings", { source: sLive });
    const elsewhere = new SyntheticSource({ scene: sLive.scene });
    elsewhere.settingsWrittenElsewhere("모래톱");
    await waitFor(() => expect(vLive.view.getByTestId("screen-settings").dataset.revision).toBe("r4"));
    await waitFor(() => expect(nowOn(vLive.view, "history")).toBe("모래톱 동시 작업 3"));
    expect(elsewhere.settingsPatchedElsewhere({ worker: { runners: { dsh: { model: "anthropic/model-a" } } } })).toEqual({ ok: true, rev: "r5" });
    await waitFor(() => expect(vLive.view.getByTestId("screen-settings").dataset.revision).toBe("r5"));
    await go(vLive.view, "accounts");
    const left = () => vLive.view.getAllByTestId("service-quota").map((row) => row.querySelector(".settings-value")?.textContent);
    await waitFor(() => expect(left()[0]).toMatch(/^다 씀/));
    sLive.scene.settings.accounts[1].limits[0].percent = 45;
    elsewhere.modelChangedElsewhere("model-c", { state: "ok", left: 55, resetAt: null });
    await waitFor(() => expect(left()[0]).toBe("남은 양 55% · 5시간 후"));
    expect(elsewhere.settingsPatchedElsewhere({ devices: { nodes: { "모래톱": { cap: 0 } } } })).toEqual({ ok: false, detail: "devices.nodes.모래톱.cap: must be an integer of 1 or more" });
    vLive.view.unmount();

    const vWide = (await openSet("#/settings/runner/codex/effort", { wide: true })).view;
    expect(vWide.queryByTestId("screen-settings")).toBeNull();
    expect(vWide.getByTestId("setting-page").querySelector(".settings-crumb")?.getAttribute("href")).toBe("#/settings/runner/codex");
    vWide.unmount();

    const vHist = (await openSet("#/settings/history")).view;
    await waitFor(() => expect(vHist.getAllByTestId("history-row")).toHaveLength(3));

    const lineFn = (changes: SettingsAuditLine["changes"]): SettingsAuditLine => ({ rev: "r9", base: "r8", at: 0, by: { kind: "cli", principal: "", device: "" }, changes });
    const cfg: Settings = { worker: { runners: { codex: { type: "command" }, dsh: { type: "command" } } } };
    const docs = { name: "docs", when: { labels_any: ["docs"] }, runner: "codex" };
    const quick = { name: "quick", when: { labels_any: ["quick"], size: ["S" as const] }, runner: "dsh" };
    expect([
      changesLine(lineFn([{ path: "devices.nodes.build-a", from: null, to: { role: "work", cap: 2 } }]), {}),
      changesLine(lineFn([{ path: "worker.runners.dsh", from: { type: "command" }, to: null }]), {}),
      changesLine(lineFn([{ path: "devices.nodes.모래톱.cap", from: 1, to: 2 }]), {}),
      changesLine(lineFn([{ path: "worker.runners.codex.access", from: "read-only", to: "full" }]), cfg),
      changesLine(lineFn([{ path: "devices", from: null, to: { nodes: { "build-a": { role: "work" }, "files-b": { role: "files" } } } }]), {}),
      changesLine(lineFn([{ path: "devices", from: { nodes: { "build-a": { cap: 1 } } }, to: { nodes: { "build-a": { cap: 3 } } } }]), {}),
      changesLine(lineFn([{ path: "worker.routing", from: [docs], to: [docs, quick] }]), {}),
      changesLine(lineFn([{ path: "worker.routing", from: [docs, quick], to: [docs] }]), {}),
      changesLine(lineFn([{ path: "worker.routing", from: [docs, quick], to: [quick, docs] }]), {}),
      changesLine(lineFn([{ path: "worker.routing", from: [docs], to: [{ ...docs, runner: "dsh" }] }]), cfg),
    ]).toEqual(["build-a 추가", "dsh 삭제", "모래톱 동시 작업 2", "Codex 접근 권한 전체", "build-a 추가 외 1개", "build-a 동시 작업 3", "quick · S 규칙 추가", "quick · S 규칙 삭제", "배정 규칙 순서", "docs → dsh"]);
  });
});

describe("work kinds", () => {
  test("every kind starts on the engine unless the default runner is a command runner", () => {
    const starts = (settings: Settings) => workKinds(settings).map(([, runner]) => runner);
    expect(workKinds({}).map(([kind]) => kind)).toEqual([...WORK_KINDS]);
    expect(starts({})).toEqual(WORK_KINDS.map(() => "lina-engine"));
    for (const outside of ["claude", "codex", "cursor", "antigravity"]) expect(starts({ worker: { default_runner: outside } })).toEqual(WORK_KINDS.map(() => "lina-engine"));
    expect(starts({ worker: { default_runner: "dsh", runners: { dsh: { type: "command", argv: ["dsh", "-"] } } } })).toEqual(WORK_KINDS.map(() => "dsh"));
  });
});

// Undo reads `busy` when it is drawn, so a turn that ended without a word would leave it off.
test("the last thing told about a refused change, and one queued behind it, is that nothing is being saved", async () => {
  const store = new Store(makeSrc("stale")), told: boolean[] = [];
  await store.invalidate([["settings"]]);
  const edits: SettingsEdits = new SettingsEdits(store, { note() {} }, () => told.push(edits.busy));
  for (const name of ["claude", "codex"]) edits.change("default-runner", { worker: { default_runner: name } });
  await waitFor(() => expect([edits.held === null, edits.busy]).toEqual([false, false]));
  expect([told[0], told.at(-1)]).toEqual([true, false]);
});

test("a missing runner keeps its last failed sign-in without offering another login", async () => {
  const source = new SyntheticSource();
  const [tool] = source.scene.devices.nodes.find(node => node.name === "모래톱")!.tools;
  Object.assign(tool, { state: "failing", missing: true, signIn: "failed", failure: null });
  const { view } = await openSet("#/settings/device/모래톱", { source });
  const row = view.getAllByTestId("machine-tool")[0];
  expect(row.textContent).toContain("도구 없음");
  expect(row.textContent).toContain(W.loginFailed);
  expect(within(row).getByRole("button").hasAttribute("disabled")).toBe(true);
});

test("only the initiating view shows a device prompt and cancellation clears it", async () => {
  const source = new SyntheticSource();
  source.scene.devices.nodes.find(node => node.name === "모래톱")!.tools[0].name = "codex";
  const { view } = await openSet("#/settings/device/모래톱", { source });
  fireEvent.click(view.getByRole("button", { name: "codex 기기 코드로 로그인" }));
  await view.findByText("TEST-ONLY");
  expect(JSON.stringify(source.scene.devices)).not.toContain("TEST-ONLY");
  fireEvent.click(view.getByRole("button", { name: "codex 로그인 취소" }));
  await waitFor(() => expect(view.queryByText("TEST-ONLY")).toBeNull());
  view.unmount();
  expect((await source.startCodexDevice("모래톱")).ok).toBe(true);
  const reopened = again(source);
  const reads = vi.spyOn(reopened, "codexPrompt");
  const next = await openSet("#/settings/device/모래톱", { source: reopened });
  await next.view.findByRole("button", { name: "codex 로그인 취소" });
  expect(reads).not.toHaveBeenCalled();
});

async function promptScreen(fetch: typeof window.fetch) {
  const source = new SyntheticSource();
  const tool = source.scene.devices.nodes.find(node => node.name === "모래톱")!.tools[0];
  tool.name = "codex";
  const http = new HttpSource("web", { fetch, token: () => null });
  Object.assign(source, { codexPrompt: http.codexPrompt });
  const start = vi.spyOn(source, "startCodexDevice");
  const { view } = await openSet("#/settings/device/모래톱", { source });
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  const click = async (name: string) => {
    fireEvent.click(view.getByRole("button", { name }));
    await tick(0);
    await tick(0);
  };
  await click("codex 기기 코드로 로그인");
  return { view, start, tool, tick, click };
}

test.each([[503, 403, false], [500, 410, false], [503, 404, true], [500, 401, true], [503, 502, true]] as const)("device prompt recovers from %i and stops on %i (previous success %s)", async (error, end, previous) => {
  const statuses = previous ? [200, error, 200, end] : [error, 200, end];
  const reads = vi.fn(async (_url: RequestInfo | URL) => Response.json({ code: "TEST-ONLY" }, { status: statuses.shift() }));
  try {
    const { view, start, tool, tick } = await promptScreen(reads);
    const prompt = () => view.queryByText("TEST-ONLY");
    if (previous) {
      expect(prompt()).not.toBeNull();
      await tick(2000);
    }
    expect(prompt()).toBeNull();
    await tick(2000);
    expect(prompt()).not.toBeNull();
    await tick(2000);
    expect(prompt()).toBeNull();
    await tick(6000);
    expect(reads).toHaveBeenCalledTimes(previous ? 4 : 3);
    for (const [url] of reads.mock.calls) expect(String(url)).toContain(`/sign-in/${tool.signInRequest}/prompt`);
    expect(start).toHaveBeenCalledTimes(1);
  } finally { vi.useRealTimers(); }
});

test("a late device prompt cannot replace the next request after cancellation", async () => {
  let finish!: (response: Response) => void;
  const late = new Promise<Response>(resolve => { finish = resolve; });
  const reads = vi.fn(async () => Response.json({ code: "NEW-ONLY" })).mockResolvedValueOnce(Response.json({ code: "OLD-ONLY" })).mockReturnValueOnce(late);
  try {
    const { view, tool, tick, click } = await promptScreen(reads);
    const first = tool.signInRequest;
    expect(view.queryByText("OLD-ONLY")).not.toBeNull();
    await tick(5000);
    expect(view.queryByText("OLD-ONLY")).toBeNull();
    await click("codex 로그인 취소");
    await click("codex 기기 코드로 로그인");
    expect(tool.signInRequest).not.toBe(first);
    finish(Response.json({ code: "OLD-ONLY" }));
    await tick(2000);
    expect(view.queryByText("OLD-ONLY")).toBeNull();
    expect(view.queryByText("NEW-ONLY")).not.toBeNull();
    expect(reads).toHaveBeenCalledTimes(4);
    await click("codex 로그인 취소");
    await tick(6000);
    expect(view.queryByText("NEW-ONLY")).toBeNull();
    expect(reads).toHaveBeenCalledTimes(4);
  } finally { vi.useRealTimers(); }
});

test("only an identified pending sign-in can be cancelled and retry is a separate action", async () => {
  const source = new SyntheticSource();
  const [tool, legacy] = source.scene.devices.nodes.find(node => node.name === "모래톱")!.tools;
  legacy.signingIn = true;
  const { view } = await openSet("#/settings/device/모래톱", { source });
  const sent = vi.spyOn(source, "signInDevice");
  const [row, pending] = view.getAllByTestId("machine-tool");
  expect(within(pending).getByRole("button").hasAttribute("disabled")).toBe(true);
  fireEvent.click(within(row).getByText(W.signIn));
  const cancel = await within(row).findByRole("button", { name: `${tool.name} 로그인 취소` });
  expect(row.textContent).toContain(W.loginRequested);
  expect(row.textContent).not.toContain(W.loggedIn);
  const first = tool.signInRequest;
  expect(first).toBeTruthy();
  fireEvent.click(cancel);
  await waitFor(() => expect(row.textContent).toContain(W.loginCancelled));
  expect(sent).toHaveBeenCalledExactlyOnceWith("모래톱", tool.name);
  fireEvent.click(within(row).getByText(W.signIn));
  await within(row).findByRole("button", { name: `${tool.name} 로그인 취소` });
  expect(tool.signInRequest).not.toBe(first);
  expect(await source.cancelDeviceSignIn("모래톱", first!)).toMatchObject({ ok: false, status: 409 });
  expect(tool.signingIn).toBe(true);
});

test.each([
  { outcome: "signed_in", checked: true, label: W.loggedIn },
  { outcome: "signed_in", label: "로그인 여부 미확인" },
  { outcome: "unverified", label: "로그인 여부 미확인" },
  { outcome: "signed_out", label: "로그인되지 않음" },
  { outcome: "check_failed", label: "로그인 상태 확인 실패" },
  { outcome: "cancelled", label: W.loginCancelled },
  { outcome: "failed", label: W.loginFailed },
  { outcome: "expired", label: W.loginExpired },
])("a runner result shows $label for $outcome only after the request ends", async ({ outcome, checked, label }) => {
  const source = new class extends SyntheticSource {
    report() { this.changed({ source: "goals", kind: "machine", id: "모래톱" }); }
  }();
  const { view, synthetic } = await openSet("#/settings/device/모래톱", { source });
  const row = view.getAllByTestId("machine-tool")[0];
  const tool = synthetic.scene.devices.nodes.find(node => node.name === "모래톱")!.tools[0];
  fireEvent.click(within(row).getByText(W.signIn));
  await waitFor(() => expect(row.textContent).toContain(W.loginRequested));
  expect(row.textContent).not.toContain(W.loggedIn);
  tool.signIn = outcome;
  if (checked) tool.signInChecked = true;
  else delete tool.signInChecked;
  delete tool.signInRequest;
  tool.signingIn = false;
  act(() => source.report());
  await waitFor(() => expect(row.textContent).toContain(label));
  expect(within(row).getByText(W.signIn).hasAttribute("disabled")).toBe(false);
  if (!checked) expect(row.textContent).not.toContain(W.loggedIn);
});

test("a settings change still queued is dropped when someone else may sign in", async () => {
  const source = new SyntheticSource(), store = new Store(source), gate = openGate(), patch = source.patchSettings.bind(source);
  await store.refresh();
  const sent = vi.spyOn(source, "patchSettings").mockImplementation(async (...args) => { await gate.promise; return patch(...args); });
  const edits = new SettingsEdits(store, { note() {} }, () => {});
  edits.change("first", {});
  edits.change("second", {});
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  edits.forget();
  gate.open();
  await edits["sending"];
  expect(sent).toHaveBeenCalledTimes(1);
});

test("a settings change that lost to another save is not offered once someone else may sign in", async () => {
  const source = new SyntheticSource(), store = new Store(source);
  await store.refresh();
  const edits = new SettingsEdits(store, { note() {} }, () => {});
  await source.patchSettings({ worker: { default_runner: "codex" } }, revisionOf(source.scene.settings).id);
  edits.change("bell", { notifications: { enabled: false } });
  await edits["sending"];
  expect(edits.held?.mine).toHaveLength(1);
  edits.forget();
  expect(edits.held).toBeNull();
});

test.each([[412], [412, 500]])("a lost change is not offered again when the sign-out comes while the settings are read (%s, %s)", async (...statuses) => {
  const at = (id: string) => ({ writable: true, revision: { id }, settings: { devices: { nodes: { a: {} } } } }) as unknown as SettingsView;
  let view = at("r0"), wait: Promise<void> | null = null;
  const gate = openGate(), write = vi.fn(async () => ({ ok: false, status: statuses[write.mock.calls.length - 1], detail: null }));
  const invalidate = vi.fn(async () => { await wait; view = at(`r${invalidate.mock.calls.length}`); });
  const edits = new SettingsEdits({ get: () => view, status: () => "ok", write, invalidate } as unknown as Store, { note() {} }, () => {});
  if (statuses.length === 1) wait = gate.promise;
  edits.change("device:a:off", { devices: { nodes: { a: { off: true } } } });
  if (statuses.length === 2) {
    await edits["sending"];
    expect(edits.held?.mine).toHaveLength(1);
    wait = gate.promise;
    edits.saveHeld();
  }
  await waitFor(() => expect(invalidate).toHaveBeenCalledTimes(statuses.length));
  edits.forget();
  gate.open();
  await edits["sending"];
  expect(edits.held).toBeNull();
});

test("a lost change discarded while the settings are read again stays discarded, and the next lost one is offered", async () => {
  const at = (id: string) => ({ writable: true, revision: { id }, settings: { devices: { nodes: { a: {}, b: {} } } } }) as unknown as SettingsView;
  let view = at("r0"), wait: Promise<void> | null = null;
  const gate = openGate(), invalidate = vi.fn(async () => { await wait; view = at(`r${invalidate.mock.calls.length}`); });
  const edits = new SettingsEdits({ get: () => view, status: () => "ok", write: async () => ({ ok: false, status: 412, detail: null }), invalidate } as unknown as Store, { note() {} }, () => {});
  const off = (node: string) => edits.change(`device:${node}:off`, { devices: { nodes: { [node]: { off: true } } } });
  off("a");
  await edits["sending"];
  expect(edits.held?.mine).toHaveLength(1);
  wait = gate.promise;
  off("b");
  await waitFor(() => expect(invalidate).toHaveBeenCalledTimes(2));
  edits.dropHeld();
  gate.open();
  await edits["sending"];
  expect(edits["lost"]?.edits.map(({ key }) => key)).toEqual(["device:b:off"]);
});

test("choosing the saved values takes the reasons of the refused ones with them", async () => {
  const view = { writable: true, revision: { id: "r0" }, settings: { devices: { nodes: { a: {}, b: {} } } } } as unknown as SettingsView, statuses = [412, 500];
  const edits = new SettingsEdits({ get: () => view, status: () => "ok", write: async () => ({ ok: false, status: statuses.shift()!, detail: null }), invalidate: async () => {} } as unknown as Store, { note() {} }, () => {});
  const keys = ["device:a:off", "device:b:off"], reasons = () => keys.map((key) => edits.error(key) !== undefined);
  for (const node of ["a", "b"]) edits.change(`device:${node}:off`, { devices: { nodes: { [node]: { off: true } } } });
  await edits["sending"];
  edits.saveHeld();
  await edits["sending"];
  expect([edits.held?.mine.length, reasons()]).toEqual([2, [true, true]]);
  edits.dropHeld();
  expect([edits.held, reasons()]).toEqual([null, [false, false]]);
});
