import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openProfile } from "./test/helpers";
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
