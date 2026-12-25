import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { createElement } from "preact";
import { afterEach, expect, test, vi } from "vitest";
import { Store } from "../../client/src/data/store";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openGate, openProfile, setWide } from "./test/helpers";
import { ROLLBACK_KEY, SettingsEdits } from "./ui/settings-edits";
import { SEP, W } from "../../client/src/words";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); delete document.documentElement.dataset.theme; });

const PLACES = ["Me", "the profile menu"] as const;
type Place = typeof PLACES[number];
type View = Pick<Awaited<ReturnType<typeof openApp>>, "getByTestId">;
const placed = (view: View, place: Place) => within(view.getByTestId(place === "Me" ? "me-quick" : "profile-menu"));
// Found by its test id: a setting that is not known has no switch role.
const openSwitch = async (source: SyntheticSource, place: Place) => {
  const view = await openApp("#/me", { source });
  if (place === "the profile menu") openProfile(view);
  return { view, me: view.getByTestId("me-quick"), toggle: placed(view, place).getByTestId("notification-switch") };
};

// A switch without a value is announced as off, so an unknown setting carries no switch role at all.
const expectUnknown = (view: View, place: Place, toggle: HTMLElement) => {
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), (toggle as HTMLButtonElement).disabled]).toEqual([null, null, true]);
  expect(toggle.textContent).toBe(W.notifyAll);
  expect(document.getElementById(toggle.getAttribute("aria-describedby")!)).toBe(placed(view, place).getByText(W.readFailed()));
};

test.each(PLACES)("on %s, a setting that was never read is neither on nor off", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  source.read = (async (name, id) => name === "settings" ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  const { view, toggle } = await openSwitch(source, place);
  await placed(view, place).findByText(W.readFailed());
  expectUnknown(view, place, toggle);
});

test.each(PLACES)("on %s, a setting still loading is neither on nor off", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  let answer = () => {};
  const late = new Promise<void>((resolve) => { answer = resolve; });
  source.read = (async (name, id) => { if (name === "settings") await late; return read(name, id); }) as SyntheticSource["read"];
  setWide();
  history.replaceState(null, "", "/app/#/me");
  const view = render(createElement(App, { store: new Store(source) }));
  if (place === "the profile menu") openProfile(view);
  const toggle = placed(view, place).getByTestId("notification-switch") as HTMLButtonElement;
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), toggle.disabled]).toEqual([null, null, true]);
  expect(toggle.textContent).toBe(W.notifyAll + W.loading);
  answer();
  await waitFor(() => expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), toggle.disabled]).toEqual(["switch", "true", false]));
});

test.each(PLACES)("on %s, one tap turns notifications off for every client, and a reload keeps the choice", async (place) => {
  const source = new SyntheticSource(), write = vi.spyOn(source, "patchSettings");
  const { toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  await waitFor(() => expect(write).toHaveBeenCalledWith({ notifications: { enabled: false } }, expect.any(String)));
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
  cleanup();
  const again = await openSwitch(new SyntheticSource({ scene: source.scene }), place);
  await waitFor(() => expect(again.toggle.textContent).toContain(W.switchOff));
  expect(again.toggle.getAttribute("aria-checked")).toBe("false");
});

test.each(PLACES)("on %s, a refused save returns to the confirmed setting, and a change made elsewhere shows", async (place) => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  await placed(view, place).findByText(W.writeFailed);
  expect(toggle.getAttribute("aria-checked")).toBe("true");
  source.settingsPatchedElsewhere({ notifications: { enabled: false } });
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
  expect(placed(view, place).queryByText(W.writeFailed)).toBeNull();
  expect(toggle.textContent).toContain(W.switchOff);
});

test("a refusal's reason outlives this app's other saves and ends with a change made elsewhere", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source, "Me");
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note: () => {} }, () => {}), write = vi.spyOn(source, "patchSettings");
  write.mockResolvedValueOnce({ ok: false, status: 422, detail: "refused" });
  edits.change("notifications", { notifications: { enabled: false } });
  await waitFor(() => expect(edits.error("notifications")).toBe("refused"));
  const before = edits.view!.revision.id;
  edits.change("other", { devices: { nodes: { "모래톱": { cap: 3 } } } });
  await waitFor(() => expect(edits.view!.revision.id).not.toBe(before));
  expect([edits.error("other"), edits.error("notifications")]).toEqual([undefined, "refused"]);
  source.settingsPatchedElsewhere({ notifications: { enabled: false } });
  await waitFor(() => expect(edits.settings().notifications?.enabled).toBe(false));
  expect(edits.error("notifications")).toBeUndefined();
});

test("a refusal that a change made elsewhere overtakes is still said once", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source, "Me"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note }, () => {}), before = edits.view!.revision.id;
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => {
    source.settingsWrittenElsewhere();
    await waitFor(() => expect(edits.view!.revision.id).not.toBe(before));
    return { ok: false, status: 503, detail: "refused" };
  });
  edits.change("notifications", { notifications: { enabled: false } });
  await waitFor(() => expect(note.mock.calls).toEqual([["refused"]]));
  expect(edits.error("notifications")).toBeUndefined();
});

test("a refusal is also said when the change made elsewhere is first read after it", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source, "Me"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => { source.settingsWrittenElsewhere(); return { ok: false, status: 503, detail: "refused" }; });
  edits.change("notifications", { notifications: { enabled: false } });
  await waitFor(() => expect(note.mock.calls).toEqual([["refused"]]));
});

test("a choice another window's save overtook is said once and not kept where the switch cannot show it", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source, "the profile menu"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note }, () => {}), device = { devices: { nodes: { "모래톱": { cap: 5 } } } };
  vi.spyOn(source, "patchSettings").mockImplementation(async () => { source.settingsWrittenElsewhere(); return { ok: false, status: 412, detail: null }; });
  edits.change("notifications", { notifications: { enabled: false } });
  edits.change("device:모래톱:cap", device);
  await waitFor(() => expect(note.mock.calls).toEqual([[W.settingsStale]]));
  expect(edits.settings().notifications?.enabled ?? true).toBe(true);
  // A settings page shows the lost device change. The switch has no place that shows one.
  expect(edits.held?.mine.map(({ path }) => path)).toEqual(["devices.nodes.모래톱.cap"]);
});

test("a choice that got no answer and is not in the newer setting is said once", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source, "Me"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let ended = 0;
  const edits = new SettingsEdits(view.store, { note }, () => { ended += 1; });
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => { source.settingsWrittenElsewhere(); return { ok: false, status: 0, detail: null }; });
  edits.change("notifications", { notifications: { enabled: false } });
  // One notice when the choice is made, one when its save has ended and the settings are read again.
  await waitFor(() => expect(ended).toBe(2));
  expect([edits.settings().notifications?.enabled ?? true, edits.error("notifications"), note.mock.calls]).toEqual([true, undefined, [[W.writeFailed]]]);
});

test.each([0, 504])("a choice that was saved without the core's answer (%i) is not called unsent", async (status) => {
  const source = new SyntheticSource(), send = source.patchSettings.bind(source), { view, toggle } = await openSwitch(source, "Me"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let ended = 0;
  const edits = new SettingsEdits(view.store, { note }, () => { ended += 1; }), before = edits.view!.revision.id;
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async (...args) => {
    await send(...args);
    await waitFor(() => expect(edits.view!.revision.id).not.toBe(before));
    return { ok: false, status, detail: null };
  });
  edits.change("notifications", { notifications: { enabled: false } });
  // One notice when the choice is made, one when its save has ended and the settings are read again.
  await waitFor(() => expect(ended).toBe(2));
  expect([edits.settings().notifications?.enabled, edits.error("notifications"), note.mock.calls]).toEqual([false, undefined, []]);
});

test.each([0, 504])("a choice made while the one before it ends without the core's answer (%i) is not lost in silence", async (status) => {
  const source = new SyntheticSource(), send = source.patchSettings.bind(source), { view, toggle } = await openSwitch(source, "Me"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note }, () => {}), write = vi.spyOn(source, "patchSettings").mockImplementationOnce(async (...args) => { await send(...args); return { ok: false, status, detail: null }; });
  edits.change("notifications", { notifications: { enabled: false } });
  edits.change("notifications", { notifications: { enabled: true } });
  await waitFor(() => expect(note.mock.calls).toEqual([[W.writeFailed]]));
  expect([edits.settings().notifications?.enabled, write.mock.calls.length]).toEqual([false, 1]);
});

test("a rule that was saved is not called unsent because the core gives its fields back in another order", async () => {
  const source = new SyntheticSource(), send = source.patchSettings.bind(source), { view, toggle } = await openSwitch(source, "Me"), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let ended = 0;
  const edits = new SettingsEdits(view.store, { note }, () => { ended += 1; }), rule = { name: "probe", runner: "lina-engine" };
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async (_, revision) => {
    expect((await send({ worker: { routing: [{ ...rule, when: { size: ["S"], labels_any: ["probe"] } }] } }, revision)).ok).toBe(true);
    return { ok: false, status: 0, detail: null };
  });
  edits.change("rules", { worker: { routing: [{ ...rule, when: { labels_any: ["probe"], size: ["S"] } }] } });
  await waitFor(() => expect(ended).toBe(2));
  expect([edits.settings().worker?.routing?.map(({ name }) => name), note.mock.calls]).toEqual([["probe"], []]);
});

test.each(PLACES)("on %s, the keyboard returns to the switch when the setting is read again without a press on the retry", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source), { view, toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  toggle.focus();
  await act(() => view.store.invalidate([["settings"]]));
  expect(document.activeElement).toBe(placed(view, place).getByRole("button", { name: W.retry }));
  down = false;
  await act(() => view.store.invalidate([["settings"]]));
  expect(document.activeElement).toBe(toggle);
});

test.each(PLACES)("on %s, after a refusal whose read failed too, a press shows its choice while it saves and a second press undoes it", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source), send = source.patchSettings.bind(source);
  let down = true, save = () => {};
  const saving = new Promise<void>((resolve) => { save = resolve; });
  const write = vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null })
    .mockImplementationOnce(async (...args) => { await saving; return send(...args); });
  const { view, toggle } = await openSwitch(source, place), menu = placed(view, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  fireEvent.click(toggle);
  await menu.findByText(W.writeFailed);
  await waitFor(() => expect(view.store.status("settings")).toBe("failed"));
  fireEvent.click(toggle);
  await waitFor(() => expect(write).toHaveBeenCalledTimes(2));
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), menu.queryByText(W.readFailed())]).toEqual(["switch", "false", null]);
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  down = false;
  save();
  await waitFor(() => expect(write.mock.calls.map(([patch]) => patch)).toEqual([false, false, true].map((enabled) => ({ notifications: { enabled } }))));
  await waitFor(() => expect(view.store.get("settings")?.settings.notifications?.enabled).toBe(true));
  expect(toggle.getAttribute("aria-checked")).toBe("true");
});

test.each(PLACES)("on %s, a refusal is announced where it was pressed, and not again when the menu closes or opens", async (place) => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source, place);
  const reasons = () => PLACES.filter((at) => at === "Me" || view.queryByTestId("profile-menu")).map((at) => placed(view, at).getByText(W.writeFailed).getAttribute("role"));
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  toggle.focus();
  fireEvent.click(toggle);
  await placed(view, place).findByText(W.writeFailed);
  expect(reasons()).toEqual(place === "Me" ? ["alert"] : [null, "alert"]);
  if (place === "the profile menu") { fireEvent.click(view.getByTestId("profile-close")); expect(reasons()).toEqual([null]); }
  openProfile(view);
  await waitFor(() => expect(reasons()).toEqual([null, null]));
  fireEvent.click(view.getByTestId("profile-close"));
  expect(reasons()).toEqual([null]);
});

test.each(PLACES)("on %s, a refusal stops being announced once the focus moves on, also where a press gives a button no focus", async (place) => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source, place), at = placed(view, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  // WebKit takes the focus off a button that is pressed by pointer.
  toggle.blur();
  fireEvent.click(toggle);
  expect((await at.findByRole("alert")).textContent).toBe(W.writeFailed);
  // On Me the card that opens the menu, in the menu another of its rows.
  await act(async () => (place === "Me" ? view.getByTestId("person") : at.getByTestId("bell")).focus());
  expect(at.getByText(W.writeFailed)).toBeTruthy();
  expect(at.queryByRole("alert")).toBeNull();
});

test.each(PLACES)("on %s, a refusal that comes after the focus moved on is announced once, until the focus moves again", async (place) => {
  const source = new SyntheticSource(), gate = openGate();
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status: 422, detail: "refused" }; });
  const { view, toggle } = await openSwitch(source, place), at = placed(view, place);
  const [next, after] = place === "Me" ? [view.getByTestId("person"), view.getByTestId("me-quick").querySelector<HTMLElement>("a, button:not([data-testid=notification-switch])")!] : [at.getByTestId("bell"), view.getByTestId("profile-close")];
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  toggle.focus();
  fireEvent.click(toggle);
  await act(async () => next.focus());
  expect(at.queryByRole("alert")).toBeNull();
  await act(async () => gate.open());
  expect((await at.findByRole("alert")).textContent).toBe("refused");
  expect(document.activeElement).toBe(next);
  await act(async () => after.focus());
  expect([at.getByText("refused").getAttribute("role"), at.queryByRole("alert")]).toEqual([null, null]);
});

test.each(PLACES)("on %s, a choice that was saved after the focus moved on leaves a later failed read quiet", async (place) => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source, place), at = placed(view, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  toggle.focus();
  fireEvent.click(toggle);
  await act(async () => (place === "Me" ? view.getByTestId("person") : at.getByTestId("bell")).focus());
  await waitFor(() => expect([toggle.getAttribute("aria-checked"), source.settingsWrites.length]).toEqual(["false", 1]));
  // Reads run in turn, so once this one is over the read after the save is too.
  await act(() => view.store.invalidate([["settings"]]));
  source.read = (async () => ({ kind: "failed", offline: false, at: 1 })) as SyntheticSource["read"];
  await act(() => view.store.invalidate([["settings"]]));
  expect([at.getByText(W.readFailed()).getAttribute("role"), at.queryByRole("alert")]).toEqual([null, null]);
});

test.each([0, 504].flatMap((status) => ([
  [status, "landed", []], [status, "did not land", [[W.writeFailed]]], [status, "cannot be looked up", [[W.rollbackUnknown]]],
] as const)))("a rollback without the core's answer (%i) that %s, while the settings changed elsewhere, says only what is known", async (status, outcome, said) => {
  const source = new SyntheticSource(), rollback = source.rollbackSettings.bind(source), read = source.read.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async (revision) => {
    if (outcome === "landed") await rollback(revision);
    source.settingsWrittenElsewhere();
    if (outcome === "cannot be looked up") source.read = (async (name, id) => name === "settingsHistory" ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
    return { ok: false, status, detail: null };
  });
  await act(() => edits.rollback());
  expect([note.mock.calls, edits.error(ROLLBACK_KEY)]).toEqual([said, undefined]);
});

test.each([0, 504].flatMap((status) => ([
  [status, "landed", [[W.writeFailed]]], [status, "did not land", [[W.writeFailed]]], [status, "cannot be looked up", [[`${W.rollbackUnknown}${SEP}${W.writeFailed}`]]],
] as const)))("a choice made while a rollback runs that gets no answer (%i) and %s is not lost in silence", async (status, outcome, said) => {
  const source = new SyntheticSource(), rollback = source.rollbackSettings.bind(source), read = source.read.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn(), gate = openGate();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {}), write = vi.spyOn(source, "patchSettings");
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async (revision) => {
    await gate.promise;
    if (outcome === "landed") await rollback(revision);
    else source.settingsWrittenElsewhere();
    if (outcome === "cannot be looked up") source.read = (async (name, id) => name === "settingsHistory" ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
    return { ok: false, status, detail: null };
  });
  const done = edits.rollback();
  edits.change("notifications", { notifications: { enabled: false } });
  await act(async () => { gate.open(); await done; });
  expect([note.mock.calls, write.mock.calls.length, edits.error(ROLLBACK_KEY)]).toEqual([said, 0, undefined]);
});

test.each([0, 503, 504].flatMap((status) => [[status, "a rollback"], [status, "another choice"]] as const))("a choice waiting behind a refusal (%i) of %s says at its own place that it was not saved", async (status, first) => {
  const source = new SyntheticSource(), view = await openApp("#/settings/history", { source }), note = vi.fn(), gate = openGate();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {}), refuse = async () => { await gate.promise; return { ok: false as const, status, detail: "refused" }; };
  const write = vi.spyOn(source, "patchSettings").mockImplementation(refuse), roll = vi.spyOn(source, "rollbackSettings").mockImplementation(refuse);
  let done = first === "a rollback" ? edits.rollback() : undefined;
  if (!done) edits.change("cap", { devices: { nodes: { x: { cap: 3 } } } });
  edits.change("notifications", { notifications: { enabled: false } });
  // A rollback behind them ends when the queue does, and is not sent.
  done ??= edits.rollback();
  await act(async () => { gate.open(); await done; });
  expect([edits.error("notifications"), edits.error(first === "a rollback" ? ROLLBACK_KEY : "cap"), note.mock.calls, write.mock.calls.length + roll.mock.calls.length]).toEqual([W.writeFailed, "refused", [], 1]);
});

test("a choice taken back behind a refused rollback lost nothing and says nothing", async () => {
  const source = new SyntheticSource(), view = await openApp("#/settings/history", { source }), note = vi.fn(), gate = openGate();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status: 503, detail: "refused" }; });
  // The value is saved first, since a setting that was never written differs from one that says the same.
  edits.change("notifications", { notifications: { enabled: true } });
  const done = edits.rollback();
  for (const enabled of [false, true]) edits.change("notifications", { notifications: { enabled } });
  await act(async () => { gate.open(); await done; });
  expect([edits.error("notifications"), edits.error(ROLLBACK_KEY), note.mock.calls]).toEqual([undefined, "refused", []]);
});

test.each([["another choice that is lost says nothing", true, undefined], ["its own refusal keeps the reason of that refusal", false, "refused"]] as const)("a choice taken back behind %s", async (_, other, said) => {
  const source = new SyntheticSource(), view = await openApp("#/settings/history", { source }), gate = openGate();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note: vi.fn() }, () => {});
  edits.change("notifications", { notifications: { enabled: true } });
  await waitFor(() => expect(edits.saving("notifications")).toBe(false));
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status: 503, detail: "refused" }; });
  if (other) edits.change("cap", { devices: { nodes: { x: { cap: 3 } } } });
  for (const enabled of [false, true]) edits.change("notifications", { notifications: { enabled } });
  // A rollback behind them ends when the queue does, and is not sent.
  const done = edits.rollback();
  await act(async () => { gate.open(); await done; });
  expect([edits.error("cap"), edits.error("notifications")]).toEqual([other ? "refused" : undefined, said]);
});

test("a choice lost behind a rollback that landed is said once, also over settings read before it", async () => {
  const source = new SyntheticSource(), rollback = source.rollbackSettings.bind(source), read = source.read.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn(), gate = openGate();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {}), before = await read("settings");
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async (revision) => {
    await gate.promise; await rollback(revision);
    source.read = (async (name, id) => name === "settings" ? before : read(name, id)) as SyntheticSource["read"];
    return { ok: false, status: 0, detail: null };
  });
  const done = edits.rollback();
  edits.change("notifications", { notifications: { enabled: false } });
  await act(async () => { gate.open(); await done; });
  expect([edits.error("notifications"), edits.error(ROLLBACK_KEY), note.mock.calls]).toEqual([undefined, undefined, [[W.writeFailed]]]);
});

test("a rollback that landed is found behind many later changes", async () => {
  const source = new SyntheticSource(), rollback = source.rollbackSettings.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async (revision) => { await rollback(revision); for (let n = 0; n < 6; n += 1) source.settingsWrittenElsewhere(); return { ok: false, status: 0, detail: null }; });
  await act(() => edits.rollback());
  expect([note.mock.calls, edits.error(ROLLBACK_KEY)]).toEqual([[], undefined]);
});

test("a rollback that the history already shows as landed leaves no error over settings read before it", async () => {
  const source = new SyntheticSource(), rollback = source.rollbackSettings.bind(source), read = source.read.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {}), before = await read("settings");
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async (revision) => {
    await rollback(revision);
    source.read = (async (name, id) => name === "settings" ? before : read(name, id)) as SyntheticSource["read"];
    return { ok: false, status: 0, detail: null };
  });
  await act(() => edits.rollback());
  expect([note.mock.calls, edits.error(ROLLBACK_KEY)]).toEqual([[], undefined]);
});

test("a rollback the core refused is said, also when another window rolled back first", async () => {
  const source = new SyntheticSource(), rollback = source.rollbackSettings.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async (revision) => { await rollback(revision); return { ok: false, status: 422, detail: "refused" }; });
  await act(() => edits.rollback());
  expect(note.mock.calls).toEqual([["refused"]]);
});

test.each(PLACES)("on %s, a refusal is still announced when the focus comes back to the switch", async (place) => {
  const source = new SyntheticSource(), gate = openGate();
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => { await gate.promise; return { ok: false, status: 0, detail: null }; });
  const { view, toggle } = await openSwitch(source, place), at = placed(view, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  toggle.focus();
  fireEvent.click(toggle);
  await act(async () => toggle.blur());
  await act(async () => gate.open());
  await at.findByRole("alert");
  await act(async () => toggle.focus());
  expect(at.getByRole("alert").textContent).toBe(W.writeFailed);
});

test.each(PLACES)("on %s, a refusal stops being announced once the switch loses the focus to nothing", async (place) => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source, place), at = placed(view, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  toggle.focus();
  fireEvent.click(toggle);
  await at.findByRole("alert");
  await act(async () => toggle.blur());
  expect([at.getByText(W.writeFailed).getAttribute("role"), at.queryByRole("alert")]).toEqual([null, null]);
});

test.each([[true, W.writeFailed], [false, W.rollbackUnknown]])("a rollback without an answer on unchanged settings, read again: %s", async (readable, said) => {
  const source = new SyntheticSource(), read = source.read.bind(source), view = await openApp("#/settings/history", { source }), note = vi.fn();
  await view.findByTestId("settings-history");
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "rollbackSettings").mockImplementationOnce(async () => {
    if (!readable) source.read = (async (name, id) => name === "settings" ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
    return { ok: false, status: 0, detail: null };
  });
  await act(() => edits.rollback());
  expect([note.mock.calls, edits.error(ROLLBACK_KEY)]).toEqual([[], said]);
});

test.each(PLACES)("on %s, a saved choice whose new setting cannot be read shows neither on nor off, and a retry reads it again", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source), write = vi.spyOn(source, "patchSettings");
  const { view, toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  toggle.focus();
  fireEvent.click(toggle);
  await placed(view, place).findByText(W.readFailed());
  // Reads run in turn, so once this one is over the reads after the save are too and the press itself no longer shows.
  await act(() => view.store.invalidate([["settings"]]));
  expectUnknown(view, place, toggle);
  const retry = placed(view, place).getByRole("button", { name: W.retry });
  expect(document.activeElement).toBe(retry);
  down = false;
  fireEvent.click(retry);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), placed(view, place).queryByText(W.readFailed())]).toEqual(["switch", "false", null]);
  expect(document.activeElement).toBe(toggle);
  expect(write).toHaveBeenCalledTimes(1);
});

test.each([
  ["the profile menu", "the menu itself, as WebKit does on a pointer press", "profile-menu", "notification-switch"],
  ["the profile menu", "another control", "bell", "bell"], ["Me", "another control", "person", "person"],
] as const)("on %s, after a retry the focus on %s ends on the right control", async (place, _, stands, ends) => {
  const source = new SyntheticSource(), read = source.read.bind(source), { view, toggle } = await openSwitch(source, place);
  const part = (id: string) => (id === "profile-menu" || id === "person" ? view.getByTestId(id) : placed(view, place).getByTestId(id));
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  await act(() => view.store.invalidate([["settings"]]));
  // A browser can focus an open dialog; jsdom needs the attribute for it.
  if (place === "the profile menu") part("profile-menu").tabIndex = -1;
  down = false;
  fireEvent.click(placed(view, place).getByRole("button", { name: W.retry }));
  part(stands).focus();
  expect(document.activeElement).toBe(part(stands));
  await waitFor(() => expect(toggle.getAttribute("role")).toBe("switch"));
  expect(document.activeElement).toBe(part(ends));
});

test.each(PLACES)("on %s, a press after a refused save sends the choice again, also when the read after the refusal failed", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  const write = vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  fireEvent.click(toggle);
  await placed(view, place).findByText(W.writeFailed);
  await waitFor(() => expect(view.store.status("settings")).toBe("failed"));
  down = false;
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect(write).toHaveBeenCalledTimes(2);
});

test.each(PLACES)("on %s, a first read that fails says so and a retry reads again without writing", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source), write = vi.spyOn(source, "patchSettings");
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  const { view, toggle } = await openSwitch(source, place), retry = await placed(view, place).findByRole("button", { name: W.retry });
  expectUnknown(view, place, toggle);
  fireEvent.click(toggle);
  down = false;
  fireEvent.click(retry);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOn));
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked")]).toEqual(["switch", "true"]);
  expect(write).not.toHaveBeenCalled();
});

test.each(PLACES)("on %s, a device that may only read shows the setting and cannot change it", async (place) => {
  const source = new SyntheticSource({ settings: "readonly" }), write = vi.spyOn(source, "patchSettings");
  source.scene.settings.revisions.push({ ...source.scene.settings.revisions.at(-1), notifications: { enabled: false } });
  const { toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect([toggle.getAttribute("aria-checked"), (toggle as HTMLButtonElement).disabled]).toEqual(["false", true]);
  fireEvent.click(toggle);
  expect(write).not.toHaveBeenCalled();
});

test.each(PLACES)("on %s, the switch comes after the notices and before the scheme", async (place) => {
  const { view, me, toggle } = await openSwitch(new SyntheticSource(), place);
  const controls = [...(place === "Me" ? view.getByTestId("screen-me") : view.getByTestId("profile-menu")).querySelectorAll<HTMLElement>("button, a[href]")].filter((el) => place !== "Me" || !el.closest("dialog"));
  const at = controls.indexOf(toggle);
  expect(controls[at - 1]).toBe(place === "Me" ? within(me).getByTestId("me-bell") : view.getByTestId("bell"));
  expect(controls[at + 1]).toBe(view.getByTestId(place === "Me" ? "me-theme-light" : "theme-light"));
  expect(controls.every((el) => el.tabIndex === 0)).toBe(true);
});

test("Me and its open menu show the same value, whichever was pressed or refused", async () => {
  const source = new SyntheticSource(), { view, me, toggle } = await openSwitch(source, "the profile menu");
  const both = () => [within(view.getByTestId("profile-menu")), within(me)].map((at) => { const row = at.getByRole("switch"); return [row.getAttribute("aria-checked"), row.querySelector("small")!.textContent]; });
  await waitFor(() => expect(both()).toEqual(Array(2).fill(["true", W.switchOn])));
  fireEvent.click(toggle);
  await waitFor(() => expect(both()).toEqual(Array(2).fill(["false", W.switchOff])));
  fireEvent.click(view.getByTestId("profile-close"));
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  fireEvent.click(within(me).getByRole("switch"));
  openProfile(view);
  await waitFor(() => expect(PLACES.map((place) => placed(view, place).queryByText(W.writeFailed)?.id)).toEqual(PLACES.map((place) => placed(view, place).getByRole("switch").getAttribute("aria-describedby"))));
  expect(both()).toEqual(Array(2).fill(["false", W.switchOff]));
});

test("the switch stands on Me and in its profile menu but not on Home, and the scheme chosen there shows on Me", async () => {
  const view = await openApp("#/talk");
  expect(view.queryByRole("switch", { name: W.notifyAll })).toBeNull();
  expect(view.queryByRole("group", { name: W.theme })).toBeNull();
  fireEvent.click(view.getByTestId("nav-settings"));
  expect(await view.findByRole("switch", { name: W.notifyAll })).toBeTruthy();
  expect(view.getByRole("group", { name: W.theme })).toBeTruthy();
  const menu = within(openProfile(view));
  expect(await menu.findByRole("switch", { name: W.notifyAll })).toBeTruthy();

  const scheme = within(menu.getByRole("group", { name: W.theme }));
  fireEvent.click(scheme.getByRole("button", { name: W.themeDark }));
  expect(document.documentElement.dataset.theme).toBe("dark");
  expect(scheme.getByRole("button", { name: W.themeDark }).getAttribute("aria-pressed")).toBe("true");
  fireEvent.click(scheme.getByRole("button", { name: W.themeLight }));
  expect(document.documentElement.dataset.theme).toBe("light");
  expect(scheme.getByRole("button", { name: W.themeLight }).getAttribute("aria-pressed")).toBe("true");

  fireEvent.click(menu.getByRole("button", { name: `${W.profile} ${W.close}` }));
  expect(view.queryByTestId("profile-menu")).toBeNull();
  expect(view.getByRole("button", { name: W.themeLight }).getAttribute("aria-pressed")).toBe("true");
});

test("the person's dot is lit only while the live connection is open", async () => {
  const view = await openApp("#/talk", { wide: true });
  const dot = () => view.getByTestId("tab-presence").getAttribute("data-tone");
  act(() => view.store.setLive("open"));
  expect(dot()).toBe("online");
  act(() => view.store.setLive("connecting"));
  expect(dot()).toBeNull();
  act(() => view.store.setLive("down"));
  expect(dot()).toBeNull();
});
