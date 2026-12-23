import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, openProfile } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

const openSwitch = async (source: SyntheticSource) => {
  const view = await openApp("#/me", { source });
  return { view, toggle: await within(openProfile(view)).findByRole("switch", { name: W.notifyAll }) };
};

test("one tap turns notifications off for every client, and a reload keeps the choice", async () => {
  const source = new SyntheticSource(), write = vi.spyOn(source, "patchSettings");
  const { toggle } = await openSwitch(source);
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("true"));
  fireEvent.click(toggle);
  await waitFor(() => expect(write).toHaveBeenCalledWith({ notifications: { enabled: false } }, expect.any(String)));
  await waitFor(() => expect(toggle.getAttribute("aria-checked")).toBe("false"));
  cleanup();
  const again = await openSwitch(source);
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
