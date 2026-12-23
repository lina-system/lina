import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openProfile } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); delete document.documentElement.dataset.theme; });

test("a refused toggle stays off, and retry keeps the schedule from the latest read", async () => {
  const source = new SyntheticSource();
  const write = vi.spyOn(source, "putDnd").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const view = await openApp("#/me", { source });
  const toggle = await within(openProfile(view)).findByRole("switch", { name: `${W.dnd} ${W.dndOff}` });
  fireEvent.click(toggle);
  await view.findByText(W.saveFailed);
  expect(toggle.getAttribute("aria-checked")).toBe("false");
  const schedule = { daily_start: "22:30", daily_end: "06:15", zone: "UTC" };
  source.settingsPatchedElsewhere({ dnd: schedule });
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  expect(write).toHaveBeenLastCalledWith(expect.objectContaining({ ...schedule, enabled: true }));
  expect(view.getAllByRole("dialog")).toEqual([view.getByTestId("profile-menu")]);
});

test("do-not-disturb and the scheme are available on Me and in the profile menu, and the owner's button marks do-not-disturb only while it is on", async () => {
  const view = await openApp("#/talk");
  const tab = view.getByTestId("nav-settings");
  expect(view.queryByRole("switch", { name: new RegExp(`^${W.dnd}`) })).toBeNull();
  expect(view.queryByRole("group", { name: W.theme })).toBeNull();
  expect(view.queryByTestId("dnd-mark")).toBeNull();

  fireEvent.click(tab);
  const person = view.getByTestId("person");
  expect(view.getByRole("group", { name: W.theme })).toBeTruthy();
  const menu = within(openProfile(view));
  const toggle = await menu.findByRole("switch", { name: `${W.dnd} ${W.dndOff}` });
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  expect(within(person).getByTestId("dnd-mark")).toBeTruthy();
  expect(within(view.getByTestId("nav-settings")).getByTestId("tab-quiet")).toBeTruthy();
  expect(person.getAttribute("aria-label")).toContain(`${W.dnd} ${W.dndOn}`);
  fireEvent.click(toggle);
  await waitFor(() => expect(view.queryByTestId("dnd-mark")).toBeNull());
  expect(person.getAttribute("aria-label")).not.toContain(W.dnd);

  const scheme = within(menu.getByRole("group", { name: W.theme }));
  fireEvent.click(scheme.getByRole("button", { name: W.themeDark }));
  expect(document.documentElement.dataset.theme).toBe("dark");
  expect(scheme.getByRole("button", { name: W.themeDark }).getAttribute("aria-pressed")).toBe("true");
  fireEvent.click(scheme.getByRole("button", { name: W.themeLight }));
  expect(document.documentElement.dataset.theme).toBe("light");
  expect(scheme.getByRole("button", { name: W.themeLight }).getAttribute("aria-pressed")).toBe("true");

  fireEvent.click(menu.getByRole("button", { name: `${W.profile} ${W.close}` }));
  expect(view.queryByTestId("profile-menu")).toBeNull();
});

test("editing the hours keeps a timed state that arrived while typing", async () => {
  const source = new SyntheticSource(), write = vi.spyOn(source, "putDnd");
  source.settingsPatchedElsewhere({ dnd: { zone: "UTC" } });
  const view = await openApp("#/settings/alerts", { wide: false, source });
  const hours = within(await view.findByTestId("settings-dnd"));
  const start = hours.getByLabelText<HTMLInputElement>(W.dndStart), end = hours.getByLabelText<HTMLInputElement>(W.dndEnd);
  await waitFor(() => expect(start.disabled).toBe(false));
  fireEvent.input(start, { target: { value: "23:30" } });
  const save = hours.getByRole<HTMLButtonElement>("button", { name: W.save });
  expect(save.disabled).toBe(true);
  fireEvent.input(end, { target: { value: "06:15" } });
  const until = new Date(Date.now() + 3600000).toISOString();
  source.settingsPatchedElsewhere({ dnd: { enabled: true, until, zone: "UTC" } });
  fireEvent.click(save);
  await waitFor(() => expect(write).toHaveBeenCalledWith({ enabled: true, until, zone: "UTC", daily_start: "23:30", daily_end: "06:15" }));
  await waitFor(() => expect(start.disabled).toBe(false));
  expect(hours.queryByRole("switch")).toBeNull();
});

test("an earlier hours draft cannot overwrite a schedule saved from another device", async () => {
  const source = new SyntheticSource(), write = vi.spyOn(source, "putDnd");
  const view = await openApp("#/settings/alerts", { wide: false, source });
  const hours = within(await view.findByTestId("settings-dnd"));
  const start = hours.getByLabelText<HTMLInputElement>(W.dndStart);
  await waitFor(() => expect(start.disabled).toBe(false));
  fireEvent.input(start, { target: { value: "21:00" } });
  fireEvent.input(hours.getByLabelText(W.dndEnd), { target: { value: "06:00" } });
  source.settingsPatchedElsewhere({ dnd: { daily_start: "23:00", daily_end: "07:00" } });
  fireEvent.click(hours.getByRole("button", { name: W.save }));
  await view.findByText(W.settingsStale);
  expect(write).not.toHaveBeenCalled();
  expect(start.value).toBe("21:00");
  fireEvent.click(hours.getByRole("button", { name: W.cancel }));
  expect(start.value).toBe("23:00");
});

test("saving restored hours keeps a manual release made on another device while editing", async () => {
  const source = new SyntheticSource(), write = vi.spyOn(source, "putDnd");
  const schedule = { daily_start: "22:30", daily_end: "06:15", zone: "UTC" };
  source.settingsPatchedElsewhere({ dnd: schedule });
  const view = await openApp("#/settings/alerts", { wide: false, source });
  const hours = within(await view.findByTestId("settings-dnd"));
  const start = hours.getByLabelText<HTMLInputElement>(W.dndStart);
  await waitFor(() => expect(start.value).toBe(schedule.daily_start));
  fireEvent.input(start, { target: { value: "21:00" } });
  const released = { ...schedule, enabled: false, override_until_next_window: new Date(Date.now() + 3600000).toISOString() };
  source.settingsPatchedElsewhere({ dnd: released });
  fireEvent.input(start, { target: { value: schedule.daily_start } });
  fireEvent.click(hours.getByRole("button", { name: W.save }));
  await waitFor(() => expect(write).toHaveBeenCalledTimes(1));
  expect(write).toHaveBeenCalledWith(expect.objectContaining(released));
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
