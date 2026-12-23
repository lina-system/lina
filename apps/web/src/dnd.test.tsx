import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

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

test("a refused save of the hours says so in the form and keeps what was typed", async () => {
  const source = new SyntheticSource();
  vi.spyOn(source, "putDnd").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const view = await openApp("#/settings/alerts", { wide: false, source });
  const hours = within(await view.findByTestId("settings-dnd"));
  const start = hours.getByLabelText<HTMLInputElement>(W.dndStart);
  await waitFor(() => expect(start.disabled).toBe(false));
  fireEvent.input(start, { target: { value: "21:00" } });
  fireEvent.input(hours.getByLabelText(W.dndEnd), { target: { value: "06:00" } });
  fireEvent.click(hours.getByRole("button", { name: W.save }));
  await hours.findByText(W.saveFailed);
  expect(start.value).toBe("21:00");
});

test("the person's portrait carries the quiet mark only while do-not-disturb is on", async () => {
  const source = new SyntheticSource(), view = await openApp("#/talk", { source });
  expect(view.queryByTestId("tab-quiet")).toBeNull();
  act(() => { source.settingsPatchedElsewhere({ dnd: { enabled: true } }); });
  await view.findByTestId("tab-quiet");
  act(() => { source.settingsPatchedElsewhere({ dnd: { enabled: false } }); });
  await waitFor(() => expect(view.queryByTestId("tab-quiet")).toBeNull());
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
