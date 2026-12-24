import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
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
