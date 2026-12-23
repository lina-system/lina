import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openProfile } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); delete document.documentElement.dataset.theme; });

const PLACES = ["Me", "the profile menu"] as const;
const openSwitch = async (source: SyntheticSource, place: typeof PLACES[number]) => {
  const view = await openApp("#/me", { source }), me = view.getByTestId("me-quick");
  return { view, me, toggle: await within(place === "Me" ? me : openProfile(view)).findByRole("switch", { name: (name) => name.startsWith(W.notifyAll) }) };
};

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
  const { toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  await within(toggle).findByText(W.writeFailed);
  expect(toggle.getAttribute("aria-checked")).toBe("true");
  source.settingsPatchedElsewhere({ notifications: { enabled: false } });
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
});

test.each(PLACES)("on %s, a saved choice whose new setting cannot be read says so instead of showing the old one, and a press reads it again", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source), write = vi.spyOn(source, "patchSettings");
  const { view, toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.textContent).toContain(W.readFailed()));
  // Reads run in turn, so once this one is over the reads after the save are too and the press itself no longer shows.
  await act(() => view.store.invalidate([["settings"]]));
  expect([toggle.getAttribute("aria-checked"), toggle.getAttribute("aria-label")]).toEqual(["false", `${W.notifyAll} ${W.retry}`]);
  down = false;
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect(toggle.getAttribute("aria-checked")).toBe("false");
  expect(write).toHaveBeenCalledTimes(1);
});

test.each(PLACES)("on %s, a press after a refused save sends the choice again, also when the read after the refusal failed", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  const write = vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  const { view, toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  fireEvent.click(toggle);
  await within(toggle).findByText(W.writeFailed);
  await waitFor(() => expect(view.store.status("settings")).toBe("failed"));
  down = false;
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOff));
  expect(write).toHaveBeenCalledTimes(2);
});

test.each(PLACES)("on %s, a first read that fails says so and a press reads again", async (place) => {
  const source = new SyntheticSource(), read = source.read.bind(source), write = vi.spyOn(source, "patchSettings");
  let down = true;
  source.read = (async (name, id) => name === "settings" && down ? { kind: "failed", offline: false, at: 1 } : read(name, id)) as SyntheticSource["read"];
  const { toggle } = await openSwitch(source, place);
  await waitFor(() => expect(toggle.textContent).toContain(W.readFailed()));
  expect([toggle.getAttribute("aria-checked"), toggle.getAttribute("aria-label")]).toEqual(["false", `${W.notifyAll} ${W.retry}`]);
  down = false;
  fireEvent.click(toggle);
  await waitFor(() => expect(toggle.textContent).toContain(W.switchOn));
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
  const both = () => [toggle, within(me).getByRole("switch")].map((el) => [el.getAttribute("aria-checked"), el.querySelector("small")!.textContent]);
  await waitFor(() => expect(both()).toEqual(Array(2).fill(["true", W.switchOn])));
  fireEvent.click(toggle);
  await waitFor(() => expect(both()).toEqual(Array(2).fill(["false", W.switchOff])));
  fireEvent.click(view.getByTestId("profile-close"));
  vi.spyOn(source, "patchSettings").mockResolvedValueOnce({ ok: false, status: 0, detail: null });
  fireEvent.click(within(me).getByRole("switch"));
  const again = within(openProfile(view)).getByRole("switch");
  await waitFor(() => expect([again, within(me).getByRole("switch")].map((el) => [el.getAttribute("aria-checked"), el.querySelector("small")!.textContent])).toEqual(Array(2).fill(["false", W.writeFailed])));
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
