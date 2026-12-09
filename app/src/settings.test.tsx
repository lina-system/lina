import { fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { App } from "./app";
import type { Settings, SettingsAuditLine, SettingsWritten } from "./api/client";
import type { WriteResult } from "./data/source";
import { Store } from "./data/store";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { changesLine } from "./model/settings";
import { clock } from "./time";
import { W } from "./words";

function setWide(wide: boolean) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
}

function source(settings: SettingsScript | null = null) {
  return new SyntheticSource({ now: Math.floor(Date.now() / 1000), settings });
}

async function open(hash: string, options: { wide?: boolean; source?: SyntheticSource } = {}) {
  setWide(options.wide ?? false);
  window.history.replaceState(null, "", `/app/${hash}`);
  const synthetic = options.source ?? source();
  const view = render(<App store={new Store(synthetic)} />);
  await waitFor(() => expect(view.getByTestId("freshness-line").textContent).toBe(""));
  await waitFor(() => expect(view.container.querySelector("[data-testid=screen-settings], [data-testid=setting-page] .rows")).not.toBeNull());
  return { view, synthetic };
}

/** Another page on the same core: a source that has served nothing yet, over the same scene. */
function again(synthetic: SyntheticSource) {
  return new SyntheticSource({ scene: synthetic.scene });
}

function switchOf(view: ReturnType<typeof render>, label: string): HTMLElement {
  return view.getByRole("switch", { name: label });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the settings screen", () => {
  test("the groups come in order: warnings, 기본값, 작업 모델, 배정 규칙, 머신, 모델, 기록, 버전; a runner reads its model and the revision is not drawn", async () => {
    const { view } = await open("#/settings");
    const screen = view.getByTestId("screen-settings");
    const order = [...screen.children].map((child) => child.getAttribute("data-testid")).filter(Boolean);
    expect(order).toEqual(["settings-warnings", "settings-defaults", "settings-runners", "settings-agents", "settings-rules", "settings-devices", "settings-models", "settings-history", "version"]);
    const warnings = view.getAllByTestId("settings-warning").map((line) => line.textContent);
    expect(warnings).toEqual(["model-c 모델의 쿼터가 다 찼습니다 · 다음 실행은 model-b로 갑니다", "model-d 모델이 꺼져 있습니다 · 다음 실행은 model-b로 갑니다"]);
    expect(within(view.getByTestId("settings-defaults")).getAllByTestId("row")[1].textContent).toBe("대체 모델model-b");
    const runners = within(view.getByTestId("settings-runners")).getAllByTestId("row").map((row) => row.querySelector(".lines")?.textContent);
    expect(runners).toEqual(["model-a높음", "model-c보통", "model-d"]);
    const rules = [...view.getByTestId("settings-rules").querySelectorAll("[data-testid=rule], [data-testid=rule-other]")].map((row) => row.textContent);
    expect(rules).toEqual(["문서 → model-c", "급함 · S → model-d", "그 외 → model-a"]);
    expect(within(view.getByTestId("devices-work")).getAllByTestId("row").map((row) => row.textContent)).toEqual(["모래톱연결됨", "솔방울연결됨 · 탐색 실패", "물레방아연결 끊김 · 글결 실패"]);
    expect(within(view.getByTestId("devices-files")).getByTestId("row").textContent).toBe("징검돌연결됨");
    expect(screen.textContent).not.toMatch(/입찰|지정/);
    expect(view.getByTestId("settings-models").textContent).toContain("켜진 모델 3개");
    expect(view.getByTestId("settings-models").textContent).not.toContain("앱에서는 모델을 켜고 끌 수 없음");
    expect(view.container.querySelector(".settings-foot")).toBeNull();
    const history = view.getAllByTestId("history-row").map((row) => row.querySelector(".title")?.textContent ?? "");
    expect(history).toHaveLength(3);
    expect(history[0]).toMatch(/^\d\d-\d\d \d\d:\d\d · 바깥 편집 · 모래톱 동시 작업 2 외 1개$/);
    expect(history[1]).toMatch(/ · 앱 · model-c 모델 model-c$/);
    expect(history[2]).toMatch(/ · CLI · 모래톱 추가 외 9개$/);
    expect(view.getByTestId("screen-settings").dataset.revision).toBe("r3");
    expect(view.queryByTestId("read-only")).toBeNull();
    expect(view.getByTestId("rollback")).toHaveProperty("disabled", false);
  });

  test("more than three warnings show the first three, then 외 n개", async () => {
    const { view } = await open("#/settings", { source: source("many-warnings") });
    expect(view.getAllByTestId("settings-warning")).toHaveLength(3);
    expect(view.getByTestId("settings-warning-more").textContent).toBe("외 1개");
  });

  test("a toggle saves at once: one merge patch with the If-Match of the settings read last, then the new revision", async () => {
    const { view, synthetic } = await open("#/settings");
    const patch = vi.spyOn(synthetic, "patchSettings");
    fireEvent.click(switchOf(view, "솔방울 켜기"));
    expect(switchOf(view, "솔방울 켜기").getAttribute("aria-checked")).toBe("false");
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r4"));
    expect(patch).toHaveBeenCalledExactlyOnceWith({ devices: { workers: { "솔방울": { off: true } } } }, "r3");
    expect(synthetic.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 200 }]);
    expect(synthetic.scene.settings.revisions[4].devices?.workers?.["솔방울"].off).toBe(true);
    expect(switchOf(view, "솔방울 켜기").getAttribute("aria-checked")).toBe("false");
    await waitFor(() => expect(view.getAllByTestId("history-row")[0].querySelector(".title")?.textContent).toMatch(/ · 앱 · 솔방울 끔$/));

    fireEvent.click(switchOf(view, "솔방울 켜기"));
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r5"));
    expect(patch).toHaveBeenLastCalledWith({ devices: { workers: { "솔방울": { off: null } } } }, "r4");
    expect(synthetic.settingsWrites.at(-1)).toEqual({ kind: "patch", ifMatch: "r4", status: 200 });
    expect(synthetic.scene.settings.revisions[5].devices?.workers?.["솔방울"]).not.toHaveProperty("off");
  });

  test("a stepper saves each step: 동시 작업 is a work machine's cap", async () => {
    const { view, synthetic } = await open("#/settings/device/모래톱");
    const patch = vi.spyOn(synthetic, "patchSettings");
    expect(view.getByTestId("setting-page").textContent).not.toMatch(/입찰|지정/);
    fireEvent.click(view.getByRole("button", { name: "동시 작업 늘리기" }));
    expect(view.getByTestId("stepper-value").textContent).toBe("3");
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(5));
    expect(patch).toHaveBeenCalledWith({ devices: { workers: { "모래톱": { cap: 3 } } } }, expect.any(String));
    fireEvent.click(switchOf(view, W.repoWork));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(6));
    expect(patch).toHaveBeenLastCalledWith({ devices: { workers: { "모래톱": { no_repo: true } } } }, expect.any(String));
    fireEvent.click(switchOf(view, W.fastMachine));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(7));
    expect(patch).toHaveBeenLastCalledWith({ devices: { workers: { "모래톱": { fast: null } } } }, expect.any(String));
    expect(synthetic.settingsWrites.map((write) => write.ifMatch)).toEqual(["r3", "r4", "r5"]);
  });

  test("a joined machine the settings hold no entry for is listed under 작업 머신, and a machine not joined is not", async () => {
    const synthetic = source();
    delete synthetic.scene.settings.revisions[3].devices;
    const machine = synthetic.scene.devices.machines[0];
    synthetic.scene.devices.machines.splice(0, synthetic.scene.devices.machines.length, { ...machine, name: "물레방아", joined: true }, { ...machine, name: "솔방울", joined: false, seenAt: null });
    const { view } = await open("#/settings", { source: synthetic });
    expect(view.getByTestId("devices-work").querySelector("h3")?.textContent).toBe("작업 머신");
    expect(within(view.getByTestId("devices-work")).getAllByTestId("row").map((row) => row.textContent)).toEqual(["물레방아연결됨"]);
    expect(view.getByTestId("settings-devices").textContent).not.toContain("솔방울");
  });

  test("a file machine's 동시 작업 is its named cap", async () => {
    const { view, synthetic } = await open("#/settings/device/징검돌");
    const patch = vi.spyOn(synthetic, "patchSettings");
    fireEvent.click(view.getByRole("button", { name: "동시 작업 늘리기" }));
    await waitFor(() => expect(patch).toHaveBeenCalledWith({ devices: { workers: { "징검돌": { named_cap: 2 } } } }, expect.any(String)));
  });

  test("a person's device is a read-only row: no switch, no page, no cap", async () => {
    const { view, synthetic } = await open("#/settings");
    const mine = view.getByTestId("devices-mine");
    expect(within(mine).getByTestId("row").textContent).toBe("나침반상태만 봅니다");
    expect(mine.querySelector("a, button, [role=switch]")).toBeNull();
    view.unmount();
    const page = await open("#/settings/device/나침반", { source: again(synthetic) });
    expect(page.view.getByTestId("setting-page").querySelector("button, [role=switch]")).toBeNull();
    expect(page.view.getByTestId("setting-page").textContent).toContain(W.statusOnly);
  });

  test("the model picker lists only what the models view serves, by service, with what is left; choosing saves", async () => {
    const { view, synthetic } = await open("#/settings/runner/codex/model");
    const groups = view.getAllByTestId("model-group");
    expect(groups.map((group) => group.querySelector("h2")?.textContent)).toEqual(["Claude", "ChatGPT"]);
    const choices = view.getAllByRole("radio");
    expect(choices.map((choice) => choice.getAttribute("aria-label"))).toEqual(["model-a · 남은 양 72% · 3시간 후", "model-b · 남은 양 40% · 2일 후", "model-c · 다 씀"]);
    expect(view.container.textContent).not.toContain("model-d");
    expect(choices[2].getAttribute("aria-checked")).toBe("true");
    expect(choices[2].querySelector(".is-red")?.textContent).toBe(W.usedUp);
    const patch = vi.spyOn(synthetic, "patchSettings");
    fireEvent.click(choices[0]);
    await waitFor(() => expect(view.getAllByRole("radio")[0].getAttribute("aria-checked")).toBe("true"));
    expect(patch).toHaveBeenCalledExactlyOnceWith({ worker: { runners: { codex: { model: "anthropic/model-a" } } } }, expect.any(String));
    fireEvent.click(view.getAllByRole("radio")[1]);
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(6));
    expect(patch).toHaveBeenLastCalledWith({ worker: { runners: { codex: { model: "anthropic/model-b" } } } }, expect.any(String));
  });

  test("생각 깊이 offers every effort the core knows; 접근 권한 and 대체 모델 save the same way", async () => {
    const { view, synthetic } = await open("#/settings/runner/claude/effort");
    expect(view.getAllByRole("radio").map((choice) => choice.textContent)).toEqual(["없음", "최소", "낮음", "보통", "높음", "매우 높음"]);
    const patch = vi.spyOn(synthetic, "patchSettings");
    fireEvent.click(view.getByRole("radio", { name: "낮음" }));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(5));
    expect(patch).toHaveBeenLastCalledWith({ worker: { runners: { claude: { model: "anthropic/model-a:low" } } } }, expect.any(String));
    view.unmount();

    const access = await open("#/settings/runner/dsh/access", { source: again(synthetic) });
    expect(access.view.getAllByRole("radio").map((choice) => choice.textContent)).toEqual(["읽기만", "작업 폴더 쓰기", "전체"]);
    fireEvent.click(access.view.getByRole("radio", { name: "작업 폴더 쓰기" }));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(6));
    expect(synthetic.scene.settings.revisions[5].worker?.runners?.dsh.access).toBe("workspace-write");
    access.view.unmount();

    const fallback = await open("#/settings/runner/codex/fallback", { source: again(synthetic) });
    fireEvent.click(fallback.view.getByRole("radio", { name: W.followDefault }));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(7));
    expect(synthetic.scene.settings.revisions[6].worker?.runners?.codex).not.toHaveProperty("fallback_model");
  });

  test("기본 모델 offers only runners that are on", async () => {
    const synthetic = source();
    synthetic.scene.settings.revisions[3].worker!.runners!.dsh.on = false;
    const { view } = await open("#/settings/default-runner", { source: synthetic });
    expect(view.getAllByRole("radio").map((choice) => choice.textContent)).toEqual(["model-a", "model-c"]);
    const patch = vi.spyOn(synthetic, "patchSettings");
    fireEvent.click(view.getByRole("radio", { name: "model-c" }));
    await waitFor(() => expect(view.getByRole("radio", { name: "model-c" }).getAttribute("aria-checked")).toBe("true"));
    expect(patch).toHaveBeenCalledWith({ worker: { default_runner: "codex" } }, expect.any(String));
  });

  test("a runner's page is titled by its model and shows no command line: the runner's program is an internal name", async () => {
    const { view } = await open("#/settings/runner/codex");
    expect(view.getByTestId("setting-page").querySelector("h1")?.textContent).toBe("model-c");
    expect(view.queryByTestId("argv")).toBeNull();
    expect(view.getByTestId("setting-page").textContent).not.toMatch(/codex|exec/);
  });

  test("a stale write (412) drops the change, reads the settings again and says so in a toast", async () => {
    const { view, synthetic } = await open("#/settings", { source: source("stale") });
    fireEvent.click(switchOf(view, "모래톱 켜기"));
    await waitFor(() => expect(view.getByTestId("toast").textContent).toBe(W.settingsStale));
    expect(view.getByTestId("toast").querySelector("button")).toBeNull();
    expect(synthetic.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 412 }]);
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r4"));
    expect(switchOf(view, "모래톱 켜기").getAttribute("aria-checked")).toBe("true");
    expect(within(view.getByTestId("devices-work")).getAllByTestId("row")[1].textContent).toBe("솔방울연결됨 · 탐색 실패");
    expect(view.queryByTestId("write-error")).toBeNull();
    fireEvent.click(switchOf(view, "모래톱 켜기"));
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r5"));
    expect(synthetic.settingsWrites.at(-1)).toEqual({ kind: "patch", ifMatch: "r4", status: 200 });
  });

  test("changes queued behind a write go only against the revision they were drawn over: another device's write in between drops them", async () => {
    const { view, synthetic } = await open("#/settings");
    const send = synthetic.patchSettings.bind(synthetic);
    const elsewhere = again(synthetic);
    const patch = vi.spyOn(synthetic, "patchSettings").mockImplementation(async (body, revision) => {
      const result = await send(body, revision);
      if (patch.mock.calls.length === 1) elsewhere.settingsWrittenElsewhere("솔방울");
      return result;
    });
    fireEvent.click(view.getByTestId("rules-edit"));
    fireEvent.click(view.getByRole("button", { name: "문서 → model-c 아래로" }));
    fireEvent.click(view.getByRole("button", { name: "급함 · S → model-d 삭제" }));
    await waitFor(() => expect(view.getByTestId("toast").textContent).toBe(W.settingsStale));
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r5"));
    expect(patch).toHaveBeenCalledOnce();
    expect(patch).toHaveBeenCalledWith({ worker: { routing: [expect.objectContaining({ name: "quick" }), expect.objectContaining({ name: "docs" })] } }, "r3");
    expect(synthetic.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 200 }]);
    expect(synthetic.scene.settings.revisions).toHaveLength(6);
    const now = synthetic.scene.settings.revisions[5];
    expect(now.devices?.workers?.["솔방울"].cap).toBe(2);
    expect(now.worker?.routing?.map((rule) => rule.name)).toEqual(["quick", "docs"]);
    expect([...view.getByTestId("settings-rules").querySelectorAll("[data-testid=rule] .title")].map((row) => row.textContent)).toEqual(["급함 · S → model-d", "문서 → model-c"]);
    expect(within(view.getByTestId("devices-work")).getAllByTestId("row")[1].textContent).toBe("솔방울연결됨 · 탐색 실패");
  });

  test("a refused write (422) puts the control back and shows the core's detail under its row", async () => {
    const { view, synthetic } = await open("#/settings");
    fireEvent.click(switchOf(view, "model-a 켜기"));
    expect(switchOf(view, "model-a 켜기").getAttribute("aria-checked")).toBe("false");
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe("worker.default_runner: runner 'claude' is off"));
    expect(switchOf(view, "model-a 켜기").getAttribute("aria-checked")).toBe("true");
    expect(view.getByTestId("write-error").closest("li")?.contains(switchOf(view, "model-a 켜기"))).toBe(true);
    expect(synthetic.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 422 }]);
    expect(synthetic.scene.settings.revisions).toHaveLength(4);
    expect(view.getByTestId("screen-settings").dataset.revision).toBe("r3");
  });

  test("a refused change (429) drops every change queued behind it: the rules end as the core has them, one reason shows", async () => {
    const { view, synthetic } = await open("#/settings");
    let answer: (result: WriteResult<SettingsWritten>) => void = () => {};
    const patch = vi.spyOn(synthetic, "patchSettings").mockImplementationOnce(() => new Promise((resolve) => (answer = resolve)));
    fireEvent.click(view.getByTestId("rules-edit"));
    fireEvent.click(view.getByRole("button", { name: "문서 → model-c 삭제" }));
    await waitFor(() => expect(view.queryByRole("button", { name: "문서 → model-c 삭제" })).toBeNull());
    fireEvent.click(view.getByRole("button", { name: "급함 · S → model-d 삭제" }));
    expect(patch).toHaveBeenCalledExactlyOnceWith({ worker: { routing: [expect.objectContaining({ name: "quick" })] } }, "r3");
    answer({ ok: false, status: 429, detail: null });
    const rules = () => [...view.getByTestId("settings-rules").querySelectorAll("[data-testid=rule] .title")].map((row) => row.textContent);
    await waitFor(() => expect(rules()).toEqual(["문서 → model-c", "급함 · S → model-d"]));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(patch).toHaveBeenCalledOnce();
    expect(synthetic.settingsWrites).toEqual([]);
    expect(synthetic.scene.settings.revisions).toHaveLength(4);
    expect(view.getAllByTestId("write-error").map((line) => line.textContent)).toEqual([W.errTooMany]);
    expect(view.getByTestId("settings-rules").contains(view.getByTestId("write-error"))).toBe(true);
    expect(view.queryByTestId("toast")).toBeNull();
  });

  test("rules: 편집 deletes and reorders, 규칙 추가 adds one last; each saves the whole list", async () => {
    const { view, synthetic } = await open("#/settings");
    const patch = vi.spyOn(synthetic, "patchSettings");
    expect(view.queryByRole("button", { name: "문서 → model-c 삭제" })).toBeNull();
    fireEvent.click(view.getByTestId("rules-edit"));
    expect(view.getByRole("button", { name: "문서 → model-c 위로" })).toHaveProperty("disabled", true);
    fireEvent.click(view.getByRole("button", { name: "문서 → model-c 아래로" }));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(5));
    expect(patch).toHaveBeenLastCalledWith({ worker: { routing: [expect.objectContaining({ name: "quick" }), expect.objectContaining({ name: "docs" })] } }, expect.any(String));
    fireEvent.click(view.getByRole("button", { name: "급함 · S → model-d 삭제" }));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(6));
    expect(synthetic.scene.settings.revisions[5].worker?.routing).toEqual([{ name: "docs", when: { labels_any: ["문서"] }, runner: "codex" }]);
    expect(view.getByTestId("rule-add").querySelector("a")?.getAttribute("href")).toBe("#/settings/rule-new");
    view.unmount();

    const page = await open("#/settings/rule-new", { source: again(synthetic) });
    const add = page.view.getByTestId("rule-save");
    expect(add).toHaveProperty("disabled", true);
    fireEvent.input(page.view.getByRole("textbox", { name: W.ruleLabel }), { target: { value: "검토" } });
    fireEvent.click(page.view.getByRole("button", { name: "M" }));
    fireEvent.click(page.view.getByRole("radio", { name: "model-d" }));
    fireEvent.click(page.view.getByTestId("rule-save"));
    await waitFor(() => expect(synthetic.scene.settings.revisions).toHaveLength(7));
    expect(synthetic.scene.settings.revisions[6].worker?.routing?.at(-1)).toEqual({ name: "rule-2", when: { labels_any: ["검토"], size: ["M"] }, runner: "dsh" });
  });

  test("편집 turns into 완료, and the rules stay in edit mode across the lists they push until 완료 or leaving 설정", async () => {
    for (const wide of [false, true]) {
      const { view } = await open("#/settings", { wide });
      const edit = () => view.getByTestId("rules-edit");
      expect(edit().textContent).toBe(W.edit);
      fireEvent.click(edit());
      expect([edit().textContent, edit().getAttribute("aria-pressed")]).toEqual([W.editDone, "true"]);
      for (const page of ["#/settings/rule-new", "#/settings/runner/codex", "#/settings"]) {
        window.location.hash = page;
        await waitFor(() => expect(view.container.querySelector(page === "#/settings" ? "[data-testid=screen-settings]" : "[data-testid=setting-page]")).not.toBeNull());
      }
      expect([edit().textContent, edit().getAttribute("aria-pressed")]).toEqual([W.editDone, "true"]);
      expect(view.getByRole("button", { name: "문서 → model-c 삭제" })).toBeTruthy();
      window.location.hash = "#/todos";
      await waitFor(() => expect(view.queryByTestId("screen-settings")).toBeNull());
      window.location.hash = "#/settings";
      await waitFor(() => expect(view.getByTestId("screen-settings")).toBeTruthy());
      expect([edit().textContent, edit().getAttribute("aria-pressed")]).toEqual([W.edit, "false"]);
      view.unmount();
    }
  });

  test("한 단계 되돌리기 asks once in a sheet; 취소 sends nothing, 되돌리기 writes the revision before as a new one", async () => {
    const { view, synthetic } = await open("#/settings");
    const rollback = vi.spyOn(synthetic, "rollbackSettings");
    fireEvent.click(view.getByTestId("rollback"));
    const sheet = view.getByTestId("rollback-sheet");
    expect(sheet.getAttribute("role")).toBe("dialog");
    expect(sheet.textContent).toContain(W.rollbackQuestion);
    fireEvent.click(view.getByTestId("rollback-cancel"));
    expect(view.queryByTestId("rollback-sheet")).toBeNull();
    expect(rollback).not.toHaveBeenCalled();

    fireEvent.click(view.getByTestId("rollback"));
    expect(view.getByTestId("rollback-confirm").textContent).toBe("이전 설정으로 되돌리기");
    expect(within(view.getByTestId("rollback-sheet")).queryByRole("button", { name: W.undo })).toBeNull();
    fireEvent.click(view.getByTestId("rollback-confirm"));
    expect(view.queryByTestId("rollback-sheet")).toBeNull();
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r4"));
    expect(rollback).toHaveBeenCalledOnce();
    expect(synthetic.settingsWrites).toEqual([{ kind: "rollback", ifMatch: "r3", status: 200 }]);
    expect(synthetic.scene.settings.revisions[4]).toEqual(synthetic.scene.settings.revisions[2]);
    expect(synthetic.scene.settings.history[3]).toMatchObject({ rev: "r4", base: "r3", rollback_of: "r3", by: { kind: "rollback" } });
    await waitFor(() => expect(view.getAllByTestId("history-row")[0].querySelector(".title")?.textContent).toMatch(/ · 되돌리기 · /));
    expect(view.getAllByTestId("history-row")).toHaveLength(4);
  });

  test("on a device that may only read: every control is off, and nothing is sent", async () => {
    const { view, synthetic } = await open("#/settings", { source: source("readonly") });
    expect(view.queryByTestId("read-only")).toBeNull();
    expect(view.getByTestId("screen-settings").textContent).not.toContain(W.settingsReadOnly);
    const controls = [...view.getByTestId("screen-settings").querySelectorAll("button")];
    expect(controls.every((control) => control.disabled)).toBe(true);
    expect(view.queryByRole("switch")).toBeNull();
    expect(within(view.getByTestId("devices-work")).getAllByTestId("row")[0].querySelector(".settings-value")?.textContent).toBe("켜짐");
    expect(within(view.getByTestId("settings-runners")).getAllByTestId("row")[0].querySelector(".settings-value")?.textContent).toBe("켜짐");
    expect(view.queryByTestId("rules-edit")).toBeNull();
    expect(view.queryByTestId("rollback")).toBeNull();
    const defaults = within(view.getByTestId("settings-defaults")).getAllByTestId("row");
    expect(defaults.map((row) => row.querySelector("a, .disclosure"))).toEqual([null, null]);
    expect(defaults.map((row) => row.textContent)).toEqual(["기본 모델model-a", "대체 모델model-b"]);
    expect(view.getByTestId("history-all").querySelector("a")).not.toBeNull();
    expect(within(view.getByTestId("settings-runners")).getAllByTestId("row")[0].querySelector("a")).not.toBeNull();
    view.unmount();
    expect(synthetic.settingsWrites).toEqual([]);
    for (const page of ["#/settings/device/모래톱", "#/settings/runner/codex", "#/settings/runner/codex/model", "#/settings/rule-new"]) {
      const pushed = await open(page, { source: again(synthetic) });
      expect(pushed.view.queryByTestId("read-only")).toBeNull();
      expect(pushed.view.getByTestId("setting-page").textContent).not.toContain(W.settingsReadOnly);
      expect(pushed.view.getByTestId("setting-page").querySelector(".rows a")).toBeNull();
      const controls = [...pushed.view.getByTestId("setting-page").querySelectorAll<HTMLButtonElement | HTMLInputElement>("button, input")];
      expect(controls.every((control) => control.matches(":disabled"))).toBe(true);
      expect(pushed.view.queryByRole("switch")).toBeNull();
      if (page === "#/settings/device/모래톱" || page === "#/settings/runner/codex") expect(pushed.view.getByTestId("setting-page").textContent).toContain("켜짐");
      pushed.view.unmount();
    }
    expect(synthetic.scene.settings.revisions).toHaveLength(4);
  });

  test("on a device that may only read, every settings page opened by its address has no enabled control", async () => {
    const synthetic = source("readonly");
    const pages = ["default-runner", "fallback", "runner/claude", "runner/codex", "runner/codex/model", "runner/codex/effort", "runner/codex/access", "runner/codex/fallback", "device/모래톱", "device/징검돌", "device/나침반", "rule-new", "models", "history"];
    for (const wide of [false, true]) {
      for (const page of pages) {
        const { view } = await open(`#/settings/${page}`, { source: again(synthetic), wide });
        await waitFor(() => expect(view.getByTestId("setting-page").querySelector(".rows, .empty")).not.toBeNull());
        const scopes = [view.getByTestId("setting-page"), ...view.queryAllByTestId("screen-settings")];
        const enabled = scopes.flatMap((scope) => [...scope.querySelectorAll<HTMLButtonElement | HTMLInputElement>("button, input, select, textarea")]).filter((control) => !control.disabled);
        expect(enabled.map((control) => `${page}: ${control.getAttribute("aria-label") ?? control.textContent}`)).toEqual([]);
        view.unmount();
      }
    }
    expect(synthetic.settingsWrites).toEqual([]);
  });

  test("settings never written: the groups show the defaults and there is nothing to roll back", async () => {
    const { view } = await open("#/settings", { source: source("empty") });
    expect(view.getByTestId("screen-settings").dataset.revision).toBe("r0");
    expect(view.getByTestId("settings-defaults").textContent).toContain("기본 모델자체 모델");
    expect(within(view.getByTestId("settings-runners")).getAllByTestId("row").map((row) => row.textContent)).toEqual(["자체 모델"]);
    expect(view.getByTestId("settings-runners").querySelector("a")?.getAttribute("href")).toMatch(/runner\/claude$/);
    expect(view.getByTestId("rule-other").textContent).toBe("그 외 → 자체 모델");
    expect(view.queryAllByTestId("history-row")).toHaveLength(0);
    expect(view.getByTestId("rollback")).toHaveProperty("disabled", true);
  });

  test("choosing a model on settings never written writes the built-in runner, never omo", async () => {
    const { view, synthetic } = await open("#/settings/runner/claude/model", { source: source("empty") });
    const patch = vi.spyOn(synthetic, "patchSettings");
    fireEvent.click(view.getAllByRole("radio")[0]);
    await waitFor(() => expect(patch).toHaveBeenCalledTimes(1));
    expect(patch).toHaveBeenCalledWith({ worker: { runners: { claude: { type: "claude", model: "anthropic/model-a" } } } }, expect.any(String));
  });

  test("the models not read: one grey line with the time of the last good list, every model 확인 못 함, the warnings say how old", async () => {
    const synthetic = source("models-down");
    const at = synthetic.scene.settings.modelsReadAt ?? 0;
    const line = `모델 상태 읽기 실패 · ${clock(at)} 기준`;
    const { view } = await open("#/settings", { source: synthetic });
    await waitFor(() => expect(view.getByTestId("models-stale").textContent).toBe(line));
    expect(view.getByTestId("screen-settings").children[0]?.getAttribute("data-testid")).toBe("models-stale");
    expect(view.getAllByTestId("settings-warning").map((each) => each.textContent)).toEqual([
      `model-c 모델의 쿼터가 다 찼습니다 · 다음 실행은 model-b로 갑니다 · ${clock(at)} 기준`,
      `model-d 모델이 꺼져 있습니다 · 다음 실행은 model-b로 갑니다 · ${clock(at)} 기준`,
    ]);
    view.unmount();
    for (const page of ["#/settings/runner/codex/model", "#/settings/fallback", "#/settings/models"]) {
      const pushed = await open(page, { source: again(synthetic) });
      await waitFor(() => expect(pushed.view.getByTestId("models-stale").textContent).toBe(line));
      const rows = pushed.view.getAllByTestId("choice");
      expect(rows.map((row) => row.querySelector(".settings-value")?.textContent)).toEqual(["확인 못 함", "확인 못 함", "확인 못 함"]);
      expect(pushed.view.getByTestId("setting-page").textContent).not.toMatch(/남은 양|다 씀/);
      pushed.view.unmount();
    }
    const runner = await open("#/settings/runner/codex", { source: again(synthetic) });
    expect(runner.view.queryByTestId("models-stale")).toBeNull();
  });

  test("a settings view with errors marks the models the same way, at the settings view's time", async () => {
    const synthetic = source();
    const read = synthetic.read.bind(synthetic);
    vi.spyOn(synthetic, "read").mockImplementation(async (name, id) => {
      const result = await read(name, id);
      if (name === "settings" && result.kind === "data") return { ...result, data: { ...result.data, at: 1_800_000_000, errors: [{ source: "magpie", message: "down" }] } } as typeof result;
      return result;
    });
    const { view } = await open("#/settings/runner/codex/model", { source: synthetic });
    await waitFor(() => expect(view.getByTestId("models-stale").textContent).toBe(`모델 상태 읽기 실패 · ${clock(1_800_000_000)} 기준`));
    expect(view.getAllByRole("radio").map((choice) => choice.getAttribute("aria-label"))).toEqual(["model-a · 확인 못 함", "model-b · 확인 못 함", "model-c · 확인 못 함"]);
  });

  test("a settings event from another device redraws the screen without a reload", async () => {
    const { view, synthetic } = await open("#/settings");
    new SyntheticSource({ scene: synthetic.scene }).settingsWrittenElsewhere("모래톱");
    await waitFor(() => expect(view.getByTestId("screen-settings").dataset.revision).toBe("r4"));
    await waitFor(() => expect(view.getAllByTestId("history-row")[0].querySelector(".title")?.textContent).toMatch(/ · 모래톱 동시 작업 3$/));
  });

  test("another device's write or a model's new state refreshes the model warnings without a reload", async () => {
    const { view, synthetic } = await open("#/settings");
    const elsewhere = new SyntheticSource({ scene: synthetic.scene });
    expect(elsewhere.settingsPatchedElsewhere({ worker: { runners: { dsh: { model: "anthropic/model-a" } } } })).toEqual({ ok: true, rev: "r4" });
    await waitFor(() => expect(view.getAllByTestId("settings-warning").map((line) => line.textContent)).toEqual(["model-c 모델의 쿼터가 다 찼습니다 · 다음 실행은 model-b로 갑니다"]));
    elsewhere.modelChangedElsewhere("model-c", { state: "ok", left: 55, resetAt: null });
    await waitFor(() => expect(view.queryByTestId("settings-warnings")).toBeNull());
    expect(view.getByTestId("screen-settings").dataset.revision).toBe("r4");
    expect(elsewhere.settingsPatchedElsewhere({ devices: { workers: { "모래톱": { cap: 0 } } } })).toEqual({ ok: false, detail: "devices.workers.모래톱.cap: must be an integer of 1 or more" });
    expect(synthetic.scene.settings.revisions).toHaveLength(5);
  });

  test("the wide window keeps the settings beside a pushed list, with a way back to its runner", async () => {
    const { view } = await open("#/settings/runner/codex/model", { wide: true });
    expect(view.getByTestId("screen-settings")).toBeTruthy();
    expect(view.getByTestId("setting-page").querySelector(".settings-crumb")?.getAttribute("href")).toBe("#/settings/runner/codex");
  });

  test("모든 기록 lists every revision", async () => {
    const { view } = await open("#/settings/history");
    await waitFor(() => expect(view.getAllByTestId("history-row")).toHaveLength(3));
  });
});

describe("what a history line says changed", () => {
  const line = (changes: SettingsAuditLine["changes"]): SettingsAuditLine => ({ rev: "r9", base: "r8", at: 0, by: { kind: "cli", principal: "", device: "" }, changes });

  // Runners still in the table, with no model, read 자체 모델. A runner the table no longer holds reads 작업 모델.
  const settings: Settings = { worker: { runners: { codex: { type: "command" }, dsh: { type: "command" } } } };

  test("it names the thing: a device or runner added or removed whole, a field with its new value; a runner reads its model", () => {
    expect(changesLine(line([{ path: "devices.workers.build-a", from: null, to: { role: "work", cap: 2 } }]), {}, [])).toBe("build-a 추가");
    expect(changesLine(line([{ path: "worker.runners.dsh", from: { type: "command" }, to: null }]), {}, [])).toBe("작업 모델 삭제");
    expect(changesLine(line([{ path: "devices.workers.모래톱.cap", from: 1, to: 2 }]), {}, [])).toBe("모래톱 동시 작업 2");
    expect(changesLine(line([{ path: "worker.runners.codex.access", from: "read-only", to: "full" }]), settings, [])).toBe("자체 모델 접근 권한 전체");
  });

  test("a whole section splits into the things in it, never a bare section word", () => {
    const written = changesLine(line([{ path: "devices", from: null, to: { workers: { "build-a": { role: "work" }, "files-b": { role: "files" } } } }]), {}, []);
    expect(written).toBe("build-a 추가 외 1개");
    const edited = changesLine(line([{ path: "devices", from: { workers: { "build-a": { cap: 1 } } }, to: { workers: { "build-a": { cap: 3 } } } }]), {}, []);
    expect(edited).toBe("build-a 동시 작업 3");
  });

  test("a rule list names the rules added, removed or changed by their labels, or says the order changed", () => {
    const docs = { name: "docs", when: { labels_any: ["docs"] }, runner: "codex" };
    const quick = { name: "quick", when: { labels_any: ["quick"], size: ["S" as const] }, runner: "dsh" };
    const path = "worker.routing";
    expect(changesLine(line([{ path, from: [docs], to: [docs, quick] }]), {}, [])).toBe("quick · S 규칙 추가");
    expect(changesLine(line([{ path, from: [docs, quick], to: [docs] }]), {}, [])).toBe("quick · S 규칙 삭제");
    expect(changesLine(line([{ path, from: [docs, quick], to: [quick, docs] }]), {}, [])).toBe("배정 규칙 순서");
    expect(changesLine(line([{ path, from: [docs], to: [{ ...docs, runner: "dsh" }] }]), settings, [])).toBe("docs → 자체 모델");
  });
});
