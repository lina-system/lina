import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { SettingsView } from "../../client/src/api/client";
import type { ReadResult } from "../../client/src/data/source";
import { Store } from "../../client/src/data/store";
import { findPlaces, settingPlaces } from "../../client/src/model/settings-places";
import { W } from "../../client/src/words";
import { App } from "./app";
import { currentSettings, revisionOf, settingsView, writeRevision } from "./data/synthetic-settings";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { reloadKeepingDrafts } from "./kept-drafts";
import { openApp, openGate } from "./test/helpers";
import { SettingsEdits } from "./ui/settings-edits";

const DAY = "하루 지출 상한", MONTH = "월 지출 상한", MARGIN = "지출 초과 허용 (%)";
const makeSrc = (settings: string | null = null) => new SyntheticSource({ now: Math.floor(Date.now() / 1000), settings: settings as SettingsScript | null });
const open = (source = makeSrc(), wide = true, page = "advanced") => openApp(`#/settings/${page}`, { source, wide });
type View = Awaited<ReturnType<typeof open>>;

const field = (view: View, label: string) => view.queryByRole("textbox", { name: label }) as HTMLInputElement | null;
const typed = (view: View) => [DAY, MONTH, MARGIN].map((label) => field(view, label)?.value);
const enter = (view: View, label: string, text: string) => fireEvent.input(field(view, label)!, { target: { value: text } });
const form = (view: View) => within(view.getByRole("form", { name: "지출 상한" }));
const saveButton = (view: View) => form(view).getByRole("button", { name: W.save }) as HTMLButtonElement;
const save = async (view: View) => {
  await waitFor(() => expect(saveButton(view).disabled).toBe(false));
  fireEvent.click(saveButton(view));
};
/** What the field is described by: the value in force once the text differs from it, and what is wrong with the text. */
const notes = (view: View, label: string) => document.getElementById(field(view, label)!.getAttribute("aria-describedby")!)?.textContent;
const limits = (day: number, month: number, margin_percent: number) => ({ day, month, margin_percent });
const answer = (source: SyntheticSource, change: (view: SettingsView) => ReadResult<SettingsView> | Promise<ReadResult<SettingsView>>) => {
  const read = source.read.bind(source);
  vi.spyOn(source, "read").mockImplementation((async (route: Parameters<typeof read>[0], id?: string) => {
    const result = await read(route, id);
    return route === "settings" ? change(settingsView(source.scene.settings, 1)) : result;
  }) as typeof source.read);
  return source;
};

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  sessionStorage.clear();
});

test("the three fields show the limits in force, not only saved ones", async () => {
  const unsaved = await open();
  expect(typed(unsaved)).toEqual(["120", "600", "50"]);
  expect(currentSettings(unsaved.source.scene.settings).spending).toBeUndefined();
  unsaved.unmount();
  const source = answer(makeSrc(), (view) => ({ kind: "data", at: 1, data: { ...view, settings: { ...view.settings, spending: limits(1_000_000, 1_000_000, 1) }, spending: limits(7_000_000, 8_000_000, 9) } }));
  expect(typed(await open(source))).toEqual(["7", "8", "9"]);
});

test("amounts are exact millionths both ways, and 0 is a limit", async () => {
  const view = await open(), patch = vi.spyOn(view.source, "patchSettings");
  expect(typed(view)[0]).toBe("120");
  for (const [text, amount] of [["0", 0], ["0.000001", 1], ["1.1", 1_100_000], ["4503599627.370497", 4_503_599_627_370_497], ["9007199254.740991", 9_007_199_254_740_991]] as const) {
    enter(view, DAY, text); enter(view, MONTH, text);
    await save(view);
    await waitFor(() => expect(patch).toHaveBeenLastCalledWith({ spending: limits(amount, amount, 50) }, expect.any(String)));
    await waitFor(() => expect(view.store.get("settings")?.spending).toEqual(limits(amount, amount, 50)));
    await waitFor(() => expect([...typed(view), notes(view, DAY)]).toEqual([text, text, "50", ""]));
  }
  enter(view, MARGIN, "0");
  await save(view);
  await waitFor(() => expect(view.store.get("settings")?.spending?.margin_percent).toBe(0));
});

test("one save sends all three limits in one write with the revision that was read", async () => {
  const view = await open(), patch = vi.spyOn(view.source, "patchSettings");
  expect(typed(view)).toEqual(["120", "600", "50"]);
  expect(saveButton(view).disabled).toBe(true);
  enter(view, DAY, "200"); enter(view, MONTH, "1,000.5"); enter(view, MARGIN, "10");
  await save(view);
  await waitFor(() => expect(typed(view)).toEqual(["200", "1000.5", "10"]));
  expect(patch).toHaveBeenCalledExactlyOnceWith({ spending: limits(200_000_000, 1_000_500_000, 10) }, "r3");
  expect(view.source.settingsWrites).toEqual([{ kind: "patch", ifMatch: "r3", status: 200 }]);
  enter(view, MARGIN, "20");
  await save(view);
  await waitFor(() => expect(patch).toHaveBeenLastCalledWith({ spending: limits(200_000_000, 1_000_500_000, 20) }, "r4"));
});

test("invalid text is not sent, is named at its field and stays beside the limit in force", async () => {
  const view = await open(), patch = vi.spyOn(view.source, "patchSettings");
  expect(typed(view)[0]).toBe("120");
  for (const [label, inForce, wrong, texts] of [
    [DAY, "적용 중 120", "0부터 9007199254.740991까지, 소수 6자리까지", ["", "-1", "1.0000001", "1e3", "1,5", "백", "9007199254.740992"]],
    [MARGIN, "적용 중 50%", "0부터 2147483647까지, 정수만", ["", "-1", "1.5", "2147483648"]],
  ] as const) for (const text of texts) {
    enter(view, label, text);
    await save(view);
    await waitFor(() => expect(notes(view, label)).toBe(inForce + wrong));
    expect([field(view, label)!.value, field(view, label)!.getAttribute("aria-invalid"), document.activeElement]).toEqual([text, "true", field(view, label)]);
    enter(view, label, label === DAY ? "120" : "50");
    await waitFor(() => expect(notes(view, label)).toBe(""));
  }
  expect(patch).not.toHaveBeenCalled();
});

test.each([
  ["refused", "worker.default_runner: runner 'claude' is off"],
  ["stale", W.settingsStale],
  ["unanswered", W.writeFailed],
])("a save that is %s says so and keeps the typed text beside the limits in force", async (script, line) => {
  const view = await open(makeSrc(script));
  expect(typed(view)).toEqual(["120", "600", "50"]);
  if (script === "unanswered") vi.spyOn(view.source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  enter(view, DAY, "200");
  await save(view);
  await waitFor(() => expect(form(view).getByRole("alert").textContent).toBe(line));
  await waitFor(() => expect([...typed(view), notes(view, DAY)]).toEqual(["200", "600", "50", "적용 중 120"]));
  expect([currentSettings(view.source.scene.settings).spending, view.queryByTestId("settings-conflict")]).toEqual([undefined, null]);
  if (script === "refused") return;
  await save(view);
  await waitFor(() => expect(currentSettings(view.source.scene.settings).spending).toEqual(limits(200_000_000, 600_000_000, 50)));
  await waitFor(() => expect([notes(view, DAY), form(view).queryByRole("alert")]).toEqual(["", null]));
});

test("after a lost save the next one waits until the settings are read again", async () => {
  const gate = openGate(), source = makeSrc("stale");
  let reading: Promise<void> | undefined;
  const view = await open(answer(source, async (data) => { await reading; return { kind: "data", at: 1, data }; }));
  expect(typed(view)).toEqual(["120", "600", "50"]);
  reading = gate.promise;
  enter(view, DAY, "200");
  await save(view);
  await waitFor(() => expect(source.settingsWrites.map(({ status }) => status)).toEqual([412]));
  await act(async () => { enter(view, MONTH, "700"); });
  expect(saveButton(view).disabled).toBe(true);
  gate.open();
  await save(view);
  await waitFor(() => expect(currentSettings(source.scene.settings).spending).toEqual(limits(200_000_000, 700_000_000, 50)));
});

test("a change from elsewhere moves the limits in force and leaves the typed text", async () => {
  const view = await open(), patch = vi.spyOn(view.source, "patchSettings");
  expect(typed(view)).toEqual(["120", "600", "50"]);
  enter(view, DAY, "200");
  act(() => { view.source.settingsPatchedElsewhere({ spending: limits(300_000_000, 700_000_000, 10) }); });
  const followed = () => expect([...typed(view), notes(view, DAY)]).toEqual(["200", "700", "10", "적용 중 300"]);
  await waitFor(followed);
  await act(async () => {});
  followed();
  await save(view);
  await waitFor(() => expect(patch).toHaveBeenCalledExactlyOnceWith({ spending: limits(200_000_000, 700_000_000, 10) }, "r4"));
});

test("a read-only device reads the limits and cannot save, and typed text outlives a moment without the right", async () => {
  const view = await open(makeSrc("readonly")), rows = () => within(view.getByTestId("settings-spending")).getAllByTestId("row").map((row) => row.textContent);
  expect(view.queryByTestId("settings-spending")).not.toBeNull();
  expect(rows()).toEqual(["하루 지출 상한120", "월 지출 상한600", "지출 초과 허용50%"]);
  expect(view.getByTestId("settings-spending").querySelector("input, button")).toBeNull();
  view.unmount();
  let writable = true;
  const moment = await open(answer(makeSrc(), (data) => ({ kind: "data", at: 1, data: { ...data, writable } })));
  enter(moment, DAY, "200");
  for (writable of [false, true]) {
    await act(async () => { await moment.store.invalidate([["settings"]]); });
    expect(field(moment, DAY)?.value).toBe(writable ? "200" : undefined);
  }
});

test("a device that is no owner's any more reads why its save failed, over the limits in force", async () => {
  const view = await open(answer(makeSrc(), (data) => ({ kind: "data", at: 1, data })));
  expect(typed(view)).toEqual(["120", "600", "50"]);
  enter(view, DAY, "200");
  await waitFor(() => expect(saveButton(view).disabled).toBe(false));
  Object.assign(view.source.scene.settings, { writable: false });
  fireEvent.click(saveButton(view));
  const group = () => within(view.getByTestId("settings-spending"));
  await waitFor(() => expect(group().queryAllByTestId("row").map((row) => row.textContent)).toEqual(["하루 지출 상한120", "월 지출 상한600", "지출 초과 허용50%"]));
  await waitFor(() => expect(group().queryByRole("alert")?.textContent).toBe("only the owner on an owner device writes the settings"));
});

test("a read that is pending, failed or without the limits claims no value", async () => {
  const claims = /120|600|50%|지출 상한\d/;
  const without = await open(answer(makeSrc(), ({ spending: _, ...data }) => ({ kind: "data", at: 1, data })));
  expect(without.queryByTestId("settings-spending")?.textContent).toBe("지출 상한하루 지출 상한확인 못 함월 지출 상한확인 못 함지출 초과 허용확인 못 함");
  expect(without.getByTestId("settings-spending").querySelector("input, button")).toBeNull();
  without.unmount();
  const gate = openGate(), failed: ReadResult<SettingsView> = { kind: "failed", offline: false, at: 1 };
  const page = await open(answer(makeSrc(), () => failed));
  await waitFor(() => expect(page.getByTestId("setting-page").textContent).toContain(W.readFailed()));
  expect(page.getByTestId("setting-page").textContent).not.toMatch(claims);
  page.unmount();
  const slow = answer(makeSrc(), async () => { await gate.promise; return failed; });
  const { getByTestId } = render(<App store={new Store(slow)} />);
  await waitFor(() => expect(getByTestId("setting-page").textContent).toContain(W.loading));
  expect(getByTestId("setting-page").textContent).not.toMatch(claims);
  await act(async () => { gate.open(); });
});

test("a reload keeps the saved limits, and the history and the undo name them in words", async () => {
  const first = await open();
  expect(typed(first)).toEqual(["120", "600", "50"]);
  enter(first, DAY, "200"); enter(first, MARGIN, "30");
  await save(first);
  await waitFor(() => expect(first.store.get("settings")?.spending).toEqual(limits(200_000_000, 600_000_000, 30)));
  first.unmount();
  const scene = first.source.scene, again = await open(new SyntheticSource({ scene }));
  expect(typed(again)).toEqual(["200", "600", "30"]);
  again.source.settingsPatchedElsewhere({ spending: limits(250_500_000, 600_000_000, 40) });
  again.unmount();

  const history = await open(new SyntheticSource({ scene }), true, "history");
  const rows = await history.findAllByTestId("history-row");
  expect(rows.slice(0, 2).map((row) => row.querySelector(".title")?.textContent)).toEqual(["하루 지출 상한 250.5 외 1개", "하루 지출 상한 200 외 2개"]);
  fireEvent.click(history.getByTestId("rollback"));
  const words = [...history.getByTestId("rollback-question").querySelectorAll(".settings-changes > li")].map((line) => line.textContent);
  expect(words).toEqual(["바뀜하루 지출 상한250.5→200", "바뀜지출 초과 허용40%→30%"]);
  fireEvent.click(history.getByTestId("rollback-confirm"));
  await waitFor(() => expect(currentSettings(scene.settings).spending).toEqual(limits(200_000_000, 600_000_000, 30)));
});

test("an undo the core refuses after an upgrade says so and leaves the limits", async () => {
  const source = makeSrc(), { settings } = source.scene, carried = limits(3_000_000, 40_000_000, 0);
  writeRevision(settings, { ...currentSettings(settings), spending: carried }, { kind: "cli", principal: "lina-core", device: "migrate" }, Math.floor(Date.now() / 1000));
  const view = await open(source, true, "history");
  expect((await view.findAllByTestId("history-row"))[0].querySelector(".title")?.textContent).toBe("하루 지출 상한 3 외 2개");
  fireEvent.click(view.getByTestId("rollback"));
  fireEvent.click(view.getByTestId("rollback-confirm"));
  await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe("an upgrade made the newest revision, which cannot be rolled back; change the settings instead"));
  expect(currentSettings(settings).spending).toEqual(carried);
});

test("the settings search finds the limits by their name and by what people call them", () => {
  const places = settingPlaces({ settings: {}, agents: [], connections: [], devices: undefined, scenarios: [] });
  for (const query of ["지출 상한", "지출", "예산", "spending", "하루 한도"]) {
    expect(findPlaces(places, query)[0], query).toMatchObject({ title: "지출 상한", path: [W.settings, W.advanced], scope: "계정 전체", to: { name: "setting", page: "advanced" } });
  }
});

test.each([true, false])("the keyboard reaches the fields and the save in order, and Enter saves (wide %s)", async (wide) => {
  const view = await open(makeSrc(), wide);
  expect(typed(view)).toEqual(["120", "600", "50"]);
  enter(view, DAY, "200");
  const controls = [...view.getByRole("form", { name: "지출 상한" }).querySelectorAll<HTMLElement>("input, button")];
  expect(controls).toEqual([field(view, DAY), field(view, MONTH), field(view, MARGIN), saveButton(view)]);
  expect(controls.every((control) => control.tabIndex === 0)).toBe(true);
  // What a browser does on Enter in a field: it presses the form's submit button.
  expect((controls[0] as HTMLInputElement).form?.querySelector("[type=submit]")).toBe(saveButton(view));
  fireEvent.submit((controls[0] as HTMLInputElement).form!);
  await waitFor(() => expect(currentSettings(view.source.scene.settings).spending?.day).toBe(200_000_000));
});

test("a limit in force does not hold the reload to a new build, and typed text does", async () => {
  const view = await open(), edits = new SettingsEdits(view.store, { note() {} }, () => {});
  expect(typed(view)).toEqual(["120", "600", "50"]);
  // This page has no database for drafts, so a reload that no text holds stops there and is reported.
  vi.spyOn(console, "error").mockImplementation(() => {});
  expect(await reloadKeepingDrafts(view.store, null, edits)).not.toBe("unsaved");
  enter(view, DAY, "200");
  expect(await reloadKeepingDrafts(view.store, null, edits)).toBe("unsaved");
});

test("a limit typed back to the old value while a save runs stays typed over the limit just saved", async () => {
  const view = await open(), gate = openGate(), patch = view.source.patchSettings.bind(view.source);
  vi.spyOn(view.source, "patchSettings").mockImplementation(async (...args) => { await gate.promise; return patch(...args); });
  enter(view, DAY, "2000");
  await save(view);
  await waitFor(() => expect(view.source.patchSettings).toHaveBeenCalledTimes(1));
  enter(view, DAY, "120");
  await act(async () => { gate.open(); });
  await waitFor(() => expect(notes(view, DAY)).toBe("적용 중 2000"));
  expect(field(view, DAY)!.value).toBe("120");
  await waitFor(() => expect(saveButton(view).disabled).toBe(false));
});

test("limits that lose to another save leave the lost choice of another setting on offer", async () => {
  const source = makeSrc(), store = new Store(source);
  await store.refresh();
  const edits = new SettingsEdits(store, { note() {} }, () => {});
  const elsewhere = (runner: string) => source.patchSettings({ worker: { default_runner: runner } }, revisionOf(source.scene.settings).id);
  await elsewhere("codex");
  edits.change("bell", { notifications: { enabled: false } });
  await edits["sending"];
  expect(edits.held?.mine).toHaveLength(1);
  await elsewhere("dsh");
  edits.change("spending", { spending: limits(1, 1, 1) }, { form: true });
  await edits["sending"];
  expect(edits.error("spending")).toBe(W.settingsStale);
  expect(edits.held?.mine).toHaveLength(1);
});
