import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import { openApp, openProfile } from "./test/helpers";
import { bindTheme } from "./theme";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); localStorage.clear(); delete document.documentElement.dataset.theme; });

test("the profile menu opens on its notices row, sets the scheme Me shows and closes back to the owner's card", async () => {
  const view = await openApp("#/me"), person = view.getByTestId("person");
  const menu = within(openProfile(view));
  expect(document.activeElement).toBe(menu.getByTestId("bell"));
  expect(menu.getByTestId("bell-unread").textContent).toContain(W.unread(2));

  const scheme = within(menu.getByRole("group", { name: W.theme }));
  for (const [name, theme] of [[W.themeDark, "dark"], [W.themeLight, "light"], [W.themeSystem, undefined]] as const) {
    fireEvent.click(scheme.getByRole("button", { name }));
    expect(document.documentElement.dataset.theme).toBe(theme);
    expect(scheme.getByRole("button", { name }).getAttribute("aria-pressed")).toBe("true");
  }
  expect(localStorage.getItem("lina-app:theme")).toBeNull();
  expect(view.getByTestId("me-theme-system").getAttribute("aria-pressed")).toBe("true");

  fireEvent.click(menu.getByRole("button", { name: `${W.profile} ${W.close}` }));
  expect(view.queryByTestId("profile-menu")).toBeNull();
  expect(document.activeElement).toBe(person);
});

test("a scheme chosen in another window is taken over here", async () => {
  bindTheme();
  const view = await openApp("#/me");
  localStorage.setItem("lina-app:theme", "dark");
  act(() => { window.dispatchEvent(new StorageEvent("storage", { key: "lina-app:theme", newValue: "dark" })); });
  expect(document.documentElement.dataset.theme).toBe("dark");
  expect(view.getByTestId("me-theme-dark").getAttribute("aria-pressed")).toBe("true");
});

test("the notices opened from Me close back to their row, which then counts none, and those opened from the menu go back to it", async () => {
  const view = await openApp("#/me"), row = view.getByTestId("me-bell");
  expect(row.textContent).toContain(W.unread(2));
  fireEvent.click(row);
  expect(document.activeElement).toBe(view.getByTestId("close-notices"));
  fireEvent.click(view.getByTestId("close-notices"));
  expect(view.queryByTestId("profile-menu")).toBeNull();
  expect(document.activeElement).toBe(row);
  await waitFor(() => expect(row.textContent).toContain(W.unread(0)));

  const menu = within(openProfile(view));
  fireEvent.click(menu.getByTestId("bell"));
  fireEvent.click(menu.getByTestId("close-notices"));
  expect(document.activeElement).toBe(menu.getByTestId("bell"));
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
