import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { createElement } from "preact";
import { afterEach, expect, test, vi } from "vitest";
import { Store } from "../../client/src/data/store";
import { App } from "./app";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openProfile, setWide } from "./test/helpers";
import { SettingsEdits } from "./ui/settings-edits";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); delete document.documentElement.dataset.theme; });

const openSwitch = async (source: SyntheticSource) => {
  const view = await openApp("#/me", { source });
  return { view, toggle: await within(openProfile(view)).findByRole("switch", { name: W.notifyAll }) };
};

// A switch without a value is announced as off, so an unknown setting carries no switch role at all.
const expectUnknown = (view: Awaited<ReturnType<typeof openApp>>, toggle: HTMLElement) => {
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), (toggle as HTMLButtonElement).disabled]).toEqual([null, null, true]);
  expect(toggle.textContent).toBe(W.notifyAll);
  expect(document.getElementById(toggle.getAttribute("aria-describedby")!)).toBe(within(view.getByTestId("profile-menu")).getByText(W.readFailed()));
};

test("a setting that was never read is neither on nor off", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  source.read = (async (name, id) => name === "settings" ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  const view = await openApp("#/me", { source });
  openProfile(view);
  await within(view.getByTestId("profile-menu")).findByText(W.readFailed());
  expectUnknown(view, view.getByTestId("notification-switch"));
});

test("a setting still loading is neither on nor off", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  let answer = () => {};
  const late = new Promise<void>((resolve) => { answer = resolve; });
  source.read = (async (name, id) => { if (name === "settings") await late; return read(name, id); }) as SyntheticSource["read"];
  setWide();
  history.replaceState(null, "", "/app/#/me");
  const view = render(createElement(App, { store: new Store(source) }));
  openProfile(view);
  const toggle = view.getByTestId("notification-switch") as HTMLButtonElement;
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), toggle.disabled]).toEqual([null, null, true]);
  expect(toggle.textContent).toBe(W.notifyAll + W.loading);
  answer();
  await waitFor(() => expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), toggle.disabled]).toEqual(["switch", "true", false]));
});

test("one tap turns notifications off for every client, and a reload keeps the choice", async () => {
  const source = new SyntheticSource(), write = vi.spyOn(source, "patchSettings");
  const { toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  await waitFor(() => expect(write).toHaveBeenCalledWith({ notifications: { enabled: false } }, expect.any(String)));
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
  cleanup();
  const again = await openSwitch(new SyntheticSource({ scene: source.scene }));
  await waitFor(() => expect(again.toggle.textContent).toContain(W.switchOff));
  expect(again.toggle.getAttribute("aria-checked")).toBe("false");
});

test("a refused save returns to the confirmed setting, and a change made elsewhere shows", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  await view.findByText(W.writeFailed);
  expect(toggle.getAttribute("aria-checked")).toBe("true");
  source.settingsPatchedElsewhere({ notifications: { enabled: false } });
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
  expect(view.queryByText(W.writeFailed)).toBeNull();
  expect(toggle.textContent).toContain(W.switchOff);
});

test("a refusal's reason outlives this app's other saves and ends with a change made elsewhere", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source);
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
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source), note = vi.fn();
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
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note }, () => {});
  vi.spyOn(source, "patchSettings").mockImplementationOnce(async () => { source.settingsWrittenElsewhere(); return { ok: false, status: 503, detail: "refused" }; });
  edits.change("notifications", { notifications: { enabled: false } });
  await waitFor(() => expect(note.mock.calls).toEqual([["refused"]]));
});

test("a choice another window's save overtook is said once and not kept where the switch cannot show it", async () => {
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source), note = vi.fn();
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
  const source = new SyntheticSource(), { view, toggle } = await openSwitch(source), note = vi.fn();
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
  const source = new SyntheticSource(), send = source.patchSettings.bind(source), { view, toggle } = await openSwitch(source), note = vi.fn();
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
  const source = new SyntheticSource(), send = source.patchSettings.bind(source), { view, toggle } = await openSwitch(source), note = vi.fn();
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  const edits = new SettingsEdits(view.store, { note }, () => {}), write = vi.spyOn(source, "patchSettings").mockImplementationOnce(async (...args) => { await send(...args); return { ok: false, status, detail: null }; });
  edits.change("notifications", { notifications: { enabled: false } });
  edits.change("notifications", { notifications: { enabled: true } });
  await waitFor(() => expect(note.mock.calls).toEqual([[W.writeFailed]]));
  expect([edits.settings().notifications?.enabled, write.mock.calls.length]).toEqual([false, 1]);
});

test("a rule that was saved is not called unsent because the core gives its fields back in another order", async () => {
  const source = new SyntheticSource(), send = source.patchSettings.bind(source), { view, toggle } = await openSwitch(source), note = vi.fn();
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

test("the keyboard returns to the switch when the setting is read again without a press on the retry", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source), { view, toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  toggle.focus();
  await act(() => view.store.invalidate([["settings"]]));
  expect(document.activeElement).toBe(within(view.getByTestId("profile-menu")).getByRole("button", { name: W.retry }));
  down = false;
  await act(() => view.store.invalidate([["settings"]]));
  expect(document.activeElement).toBe(toggle);
});

test("after a refusal whose read failed too, a press shows its choice while it saves and a second press undoes it", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source), send = source.patchSettings.bind(source);
  let down = true, save = () => {};
  const saving = new Promise<void>((resolve) => { save = resolve; });
  const write = vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null })
    .mockImplementationOnce(async (...args) => { await saving; return send(...args); });
  const { view, toggle } = await openSwitch(source), menu = within(view.getByTestId("profile-menu"));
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

test("a refusal is announced where it was pressed, and not again when the menu opens anew", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  expect((await within(view.getByTestId("profile-menu")).findByRole("alert")).textContent).toBe(W.writeFailed);
  fireEvent.click(view.getByTestId("profile-close"));
  const again = within(openProfile(view));
  expect(await again.findByText(W.writeFailed)).toBeTruthy();
  expect(again.queryByRole("alert")).toBeNull();
});

test("a refusal stops being announced once the focus moves on, also where a press gives a button no focus", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source), menu = within(view.getByTestId("profile-menu"));
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  // WebKit takes the focus off a button that is pressed by pointer.
  toggle.blur();
  fireEvent.click(toggle);
  expect((await menu.findByRole("alert")).textContent).toBe(W.writeFailed);
  await act(async () => view.getByTestId("profile-close").focus());
  expect(menu.getByText(W.writeFailed)).toBeTruthy();
  expect(menu.queryByRole("alert")).toBeNull();
});

test("a saved choice whose new setting cannot be read shows neither on nor off, and a retry reads it again", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source), write = vi.spyOn(source, "patchSettings");
  const { view, toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  toggle.focus();
  fireEvent.click(toggle);
  await within(view.getByTestId("profile-menu")).findByText(W.readFailed());
  // Reads run in turn, so once this one is over the reads after the save are too and the press itself no longer shows.
  await act(() => view.store.invalidate([["settings"]]));
  expectUnknown(view, toggle);
  const retry = within(view.getByTestId("profile-menu")).getByRole("button", { name: W.retry });
  expect(document.activeElement).toBe(retry);
  down = false;
  fireEvent.click(retry);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect([toggle.getAttribute("role"), toggle.getAttribute("aria-checked"), within(view.getByTestId("profile-menu")).queryByText(W.readFailed())]).toEqual(["switch", "false", null]);
  expect(document.activeElement).toBe(toggle);
  expect(write).toHaveBeenCalledTimes(1);
});

test.each([["the menu itself, as WebKit does on a pointer press", "profile-menu", "notification-switch"], ["another control", "bell", "bell"]])("after a retry the focus on %s ends on the right control", async (_, stands, ends) => {
  const source = new SyntheticSource(), read = source.read.bind(source), { view, toggle } = await openSwitch(source), menu = view.getByTestId("profile-menu");
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  await act(() => view.store.invalidate([["settings"]]));
  // A browser can focus an open dialog; jsdom needs the attribute for it.
  menu.tabIndex = -1;
  down = false;
  fireEvent.click(within(menu).getByRole("button", { name: W.retry }));
  view.getByTestId(stands).focus();
  await waitFor(() => expect(toggle.getAttribute("role")).toBe("switch"));
  expect(document.activeElement).toBe(view.getByTestId(ends));
});

test("a press after a refused save sends the choice again, also when the read after the refusal failed", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  const write = vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  fireEvent.click(toggle);
  await view.findByText(W.writeFailed);
  await waitFor(() => expect(view.store.status("settings")).toBe("failed"));
  down = false;
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect(write).toHaveBeenCalledTimes(2);
});

test("the switch stands only in the profile menu, and the scheme chosen there shows on Me", async () => {
  const view = await openApp("#/talk");
  expect(view.queryByRole("switch", { name: W.notifyAll })).toBeNull();
  expect(view.queryByRole("group", { name: W.theme })).toBeNull();
  fireEvent.click(view.getByTestId("nav-settings"));
  expect(view.queryByRole("switch", { name: W.notifyAll })).toBeNull();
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
