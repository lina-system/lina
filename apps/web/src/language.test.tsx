import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { W } from "../../client/src/words";
import { SyntheticSource, type SettingsScript } from "./data/synthetic-source";
import { navigate } from "./router";
import { holdReads, openApp, openGate, openProfile, typeText } from "./test/helpers";

const KEY = "lina-app:language", DRAFT = "쓰던 말";
afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  localStorage.clear();
  sessionStorage.clear();
});

const makeSrc = (settings: SettingsScript | null = null) => new SyntheticSource({ now: Math.floor(Date.now() / 1000), settings });
type View = Awaited<ReturnType<typeof openApp>>;
const go = (page: string) => act(async () => navigate({ name: "setting", page }));
async function choose(view: View, name: string) {
  const group = within(await view.findByTestId("settings-language"));
  await act(async () => { fireEvent.click(group.getByRole("radio", { name })); });
  return group;
}

// This browser has no IndexedDB, so the drafts cannot be kept. The change that does keep them is in tests/language.spec.ts.
test.each([[null], ["ko"]])("drafts that cannot be kept hold the change back, with %s chosen before", async (before) => {
  if (before) localStorage.setItem(KEY, before);
  vi.spyOn(console, "error").mockImplementation(() => {});
  const view = await openApp("#/talk/ag-1"), field = async () => await view.findByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement;
  typeText(await field(), DRAFT);
  await go("language");
  const group = await choose(view, "English");
  await waitFor(() => expect(group.getByText(W.updateFailed)).toBeTruthy());
  expect(localStorage.getItem(KEY)).toBe(before);
  expect(group.getByRole("radio", { name: "한국어" }).getAttribute("aria-checked")).toBe("true");
  await act(async () => navigate({ name: "talk", id: "ag-1" }));
  expect((await field()).value).toBe(DRAFT);
});

test("a setting that lost to another window's save holds the change back and is still offered", async () => {
  const view = await openApp("#/settings/devices", { source: makeSrc("stale") });
  fireEvent.click(await view.findByRole("switch", { name: "모래톱 켜기" }));
  await view.findByTestId("settings-conflict");
  await go("language");
  const group = await choose(view, "English");
  await waitFor(() => expect(group.getByText(W.updateSetting)).toBeTruthy());
  expect(localStorage.getItem(KEY)).toBeNull();
  expect(view.getByTestId("settings-conflict").textContent).toContain("모래톱");
});

const turnOff = async (view: View) => fireEvent.click(await view.findByRole("switch", { name: "모래톱 켜기" }));
async function undo(view: View) {
  await waitFor(() => expect(view.getByTestId("rollback").hasAttribute("disabled")).toBe(false));
  fireEvent.click(view.getByTestId("rollback"));
  fireEvent.click(view.getByTestId("rollback-confirm"));
}
const failSettings = (source: SyntheticSource) => {
  const read = source.read.bind(source);
  return vi.spyOn(source, "read").mockImplementation(((route: Parameters<typeof read>[0], id?: string) => (route === "settings" ? Promise.resolve({ kind: "failed", status: 500, offline: false, retryable: false }) : read(route, id))) as typeof source.read);
};
const quiet = async (view: View) => fireEvent.click(await within(openProfile(view)).findByRole("switch", { name: `${W.dnd} ${W.dndOff}` }));

test.each([
  ["a setting just saved", null, "settings", "#/settings/devices", turnOff], ["a setting that just lost to another window", "stale", "settings", "#/settings/devices", turnOff],
  ["an undo just saved", null, "settings", "#/settings/history", undo], ["do-not-disturb about to be saved", null, "dnd", "#/me", quiet],
] as const)("%s holds the change back while the core is read again", async (_, script, route, hash, change) => {
  const source = makeSrc(script), view = await openApp(hash, { source }), reads = holdReads(source, route);
  await change(view);
  await waitFor(() => expect([reads.waiting(), view.store.writing]).toEqual([true, 0]));
  await go("language");
  const group = await choose(view, "English");
  await waitFor(() => expect(group.getByText(W.updateBusy)).toBeTruthy());
  expect(localStorage.getItem(KEY)).toBeNull();
  await act(async () => reads.open());
  if (script) expect((await view.findByTestId("settings-conflict")).textContent).toContain("모래톱");
});

test("a goal message still being sent holds the change back", async () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const source = makeSrc(), talk = source.talk.bind(source), gate = openGate();
  const sent = vi.spyOn(source, "talk").mockImplementation(async (...args) => { await gate.promise; return talk(...args); });
  const view = await openApp("#/talk/ag-1", { source });
  await act(async () => navigate({ name: "thread", agent: "ag-1", id: "G1" }));
  const thread = within(await view.findByTestId("goal-thread"));
  typeText(await thread.findByRole("textbox", { name: W.talkField }) as HTMLTextAreaElement, DRAFT);
  fireEvent.click(thread.getByRole("button", { name: W.send }));
  await waitFor(() => expect(sent).toHaveBeenCalledTimes(1));
  await go("language");
  const group = await choose(view, "English");
  await waitFor(() => expect(group.getByText(W.updateBusy)).toBeTruthy());
  expect(localStorage.getItem(KEY)).toBeNull();
  await act(async () => gate.open());
});

// The switch is back where the old copy has it, so no banner names the lost choice. Without IndexedDB, a change that nothing holds back ends in `updateFailed`.
test.each([
  ["is offered once they are read again", false, W.updateSetting], ["lets it go once they are read again with that choice saved", true, W.updateFailed],
])("a lost choice that equals the old copy on screen holds the change back while the settings cannot be read, and %s", async (_, savedElsewhere, then) => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const source = makeSrc(), view = await openApp("#/settings/devices", { source });
  await view.findByRole("switch", { name: "모래톱 켜기" });
  const failing = failSettings(source);
  await turnOff(view);
  fireEvent.click(view.getByRole("switch", { name: "모래톱 켜기" }));
  await view.findByText(W.settingsStale);
  expect([source.settingsWrites.map(({ status }) => status), view.queryByTestId("settings-conflict")]).toEqual([[200], null]);
  await go("language");
  const group = await choose(view, "English");
  await waitFor(() => expect(group.getByText(W.updateBusy)).toBeTruthy());
  failing.mockRestore();
  await act(async () => { if (savedElsewhere) source.settingsPatchedElsewhere({ devices: { nodes: { "모래톱": { off: null } } } }); await view.store.invalidate([["settings"]]); });
  expect(view.queryByTestId("settings-conflict") === null).toBe(savedElsewhere);
  await choose(view, "English");
  await waitFor(() => expect(group.getByText(then)).toBeTruthy());
});

test("a browser that cannot keep the choice says so and stays as it is", async () => {
  const view = await openApp("#/settings/language"), write = Storage.prototype.setItem;
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
    if (key === KEY) throw new DOMException("full", "QuotaExceededError");
    write.call(this, key, value);
  });
  const group = await choose(view, "English");
  expect(group.getByText(W.languageUnkept)).toBeTruthy();
});

test.each([["readonly"], ["down"]] as const)("the language is this device's own choice: open with settings %s", async (script) => {
  const source = makeSrc(script === "readonly" ? script : null);
  if (script === "down") failSettings(source);
  const view = await openApp("#/settings/language", { source }), group = within(await view.findByTestId("settings-language"));
  expect(group.getAllByRole<HTMLButtonElement>("radio").map((each) => [each.textContent, each.disabled])).toEqual([["한국어", false], ["English", false]]);
});

test("the settings menu and index lead to the language, and the search finds it by either language", async () => {
  const view = await openApp("#/settings");
  expect(within(view.getByTestId("menu-language")).getByRole("link").getAttribute("href")).toBe("#/settings/language");
  expect(view.getByTestId("index-language").textContent).toContain("한국어");
  for (const query of ["언어", "영어", "language", "English"]) {
    fireEvent.input(view.getByTestId("settings-search"), { target: { value: query } });
    expect(view.getAllByTestId("settings-result")[0].querySelector("a")!.getAttribute("href")).toBe("#/settings/language");
  }
});
