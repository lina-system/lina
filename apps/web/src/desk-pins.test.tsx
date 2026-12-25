import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { DeskTree } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { storedCopy } from "../../client/src/data/stored";
import { TOKEN_KEY } from "../../client/src/data/token";
import { FILE_WORDS, REPORT_WORD, W } from "../../client/src/words";
import { App } from "./app";
import { SyntheticVersions } from "./data/synthetic-desk-versions";
import { SyntheticSource } from "./data/synthetic-source";
import { navigate } from "./router";
import { openApp, openLink, setWide } from "./test/helpers";

const KEY = "lina-app:desk-pins";
afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); sessionStorage.clear(); });

/** A Desk whose file list the test can change, as another client or a withdrawn access would. */
async function desk(edit: (tree: DeskTree) => void = () => {}) {
  const source = new SyntheticSource(), read = source.read.bind(source), first = await read("desk");
  if (first.kind !== "data") throw new Error("the fixture Desk is missing");
  const tree = structuredClone(first.data) as DeskTree;
  edit(tree);
  vi.spyOn(source, "read").mockImplementation((async (name: "desk", id?: string) => name === "desk" ? { ...first, data: structuredClone(tree) } : read(name, id)) as typeof source.read);
  return { source, tree };
}
type View = Awaited<ReturnType<typeof openApp>>;
const pinButtons = (view: View, name: string) => view.findAllByRole("button", { name: `${name} ${W.pinned}` });
const pinned = (view: View) => view.queryByRole("region", { name: W.pinned });

test.each([true, false])("a pinned file keeps its card over a reload until it is unpinned (window %s)", async (wide) => {
  const { source } = await desk(), content = vi.spyOn(source, "deskFile");
  const view = await openApp("#/desk", { source, wide });
  const [button] = await pinButtons(view, "quote.pdf");
  expect([button.getAttribute("aria-pressed"), pinned(view)]).toEqual(["false", null]);
  fireEvent.click(button);
  expect(within(pinned(view)!).getAllByRole("button")).toHaveLength(1);
  cleanup();
  const again = await openApp("#/desk", { source, wide }), [kept] = await pinButtons(again, "quote.pdf");
  expect(kept.getAttribute("aria-pressed")).toBe("true");
  expect(pinned(again)!.textContent).toContain("quote");
  fireEvent.click(kept);
  expect([kept.getAttribute("aria-pressed"), pinned(again)]).toEqual(["false", null]);
  expect(content).not.toHaveBeenCalled();
});

test("two files of one name are pinned and opened apart", async () => {
  const { source } = await desk((tree) => {
    const file = tree.inbox.entries.find((entry) => entry.path === "quote.pdf")!;
    tree.areas.flatMap((area) => area.repos).find((repo) => repo.repo === "studio")!.entries.push({ ...file });
  });
  const view = await openApp("#/desk", { source });
  fireEvent.click(await within(view.getByTestId("screen-desk")).findByRole("button", { name: /^studio/ }));
  const [inbox, studio] = await pinButtons(view, "quote.pdf");
  fireEvent.click(studio);
  expect([inbox, studio].map((button) => button.getAttribute("aria-pressed"))).toEqual(["false", "true"]);
  // An open folder takes the cards' place in a window, so the card is reached from the Desk itself.
  fireEvent.click(within(view.container.querySelector<HTMLElement>(".desk-trail")!).getByRole("button", { name: W.desk }));
  fireEvent.click(within(pinned(view)!).getByRole("button"));
  await waitFor(() => expect(window.location.hash).toBe("#/desk/studio/quote.pdf"));
});

test.each([true, false])("two pinned files of one name open with their own text and version, and Back returns to the Desk (window %s)", async (wide) => {
  const { source } = await desk((tree) => {
    const file = tree.inbox.entries.find((entry) => entry.path === "quote.pdf")!;
    for (const repo of [tree.inbox, tree.areas.flatMap((area) => area.repos).find((one) => one.repo === "studio")!]) repo.entries.push({ ...file, path: "same.txt" });
  });
  const versions = new SyntheticVersions({ "inbox/same.txt": ["inbox text"], "studio/same.txt": ["first", "second", "studio text"] }, () => 1_800_000_000);
  Object.assign(source, { deskVersions: versions });
  vi.spyOn(source, "deskFile").mockImplementation(async (repo, path) => {
    const head = versions.head(repo, path)!, blob = new Blob([head.text]);
    return { ok: true, kind: "bytes", size: blob.size, blob, etag: head.commit };
  });
  localStorage.setItem(KEY, JSON.stringify(["inbox/same.txt", "studio/same.txt"]));
  const view = await openApp("#/desk", { source, wide });
  await waitFor(() => expect(within(pinned(view)!).getAllByRole("button")).toHaveLength(2));
  for (const [repo, text, version] of [["inbox", "inbox text", 1], ["studio", "studio text", 3]] as const) {
    fireEvent.click(within(pinned(view)!).getAllByRole("button").find((card) => card.textContent!.includes("studio") === (repo === "studio"))!);
    await waitFor(() => expect(window.location.hash).toBe(`#/desk/${repo}/same.txt`));
    const file = within(await view.findByTestId("screen-file"));
    await waitFor(() => expect(view.getByTestId("screen-file").textContent).toContain(text));
    expect((await file.findAllByText(REPORT_WORD.currentVersion(version))).length).toBeGreaterThan(0);
    act(() => window.history.back());
    await waitFor(() => expect([window.location.hash, pinned(view) && within(pinned(view)!).getAllByRole("button").length]).toEqual(["#/desk", 2]));
  }
});

test("a pin whose file is out of reach shows nothing, and a new change does not pin a file again", async () => {
  const { source, tree } = await desk(), content = vi.spyOn(source, "deskFile");
  const view = await openApp("#/desk", { source });
  fireEvent.click((await pinButtons(view, "quote.pdf"))[0]);
  const entries = tree.inbox.entries, file = entries.find((entry) => entry.path === "quote.pdf")!;
  tree.inbox.entries = entries.filter((entry) => entry !== file);
  await act(() => view.store.invalidate([["desk"]]));
  await waitFor(() => expect(pinned(view)).toBeNull());
  expect(view.getByTestId("screen-desk").textContent).not.toContain("quote");
  expect(content).not.toHaveBeenCalled();
  tree.inbox.entries = entries;
  await act(() => view.store.invalidate([["desk"]]));
  fireEvent.click((await pinButtons(view, "quote.pdf"))[0]);
  file.changed_at += 10_000_000;
  await act(() => view.store.invalidate([["desk"]]));
  await waitFor(() => expect(within(view.getByRole("region", { name: FILE_WORDS.recent })).getAllByRole("button")[0].textContent).toContain("quote"));
  expect(pinned(view)).toBeNull();
});

test("an unpin in another window holds when this one pins the next file", async () => {
  localStorage.setItem(KEY, JSON.stringify(["inbox/quote.pdf"]));
  const { source } = await desk(), view = await openApp("#/desk", { source });
  const [button] = await pinButtons(view, "quote.pdf");
  expect(button.getAttribute("aria-pressed")).toBe("true");
  localStorage.setItem(KEY, JSON.stringify(["studio/readme.md"]));
  act(() => { window.dispatchEvent(new StorageEvent("storage", { key: KEY })); });
  expect(button.getAttribute("aria-pressed")).toBe("false");
  fireEvent.click(button);
  expect(JSON.parse(localStorage.getItem(KEY)!)).toEqual(["studio/readme.md", "inbox/quote.pdf"]);
});

test("a pin another window saved a moment ago is kept, before its event arrives here", async () => {
  const { source } = await desk(), view = await openApp("#/desk", { source });
  const [button] = await pinButtons(view, "quote.pdf");
  localStorage.setItem(KEY, JSON.stringify(["studio/readme.md"]));
  fireEvent.click(button);
  expect(JSON.parse(localStorage.getItem(KEY)!)).toEqual(["studio/readme.md", "inbox/quote.pdf"]);
  expect(button.getAttribute("aria-pressed")).toBe("true");
});

test("a star follows when another window clears all of the storage", async () => {
  localStorage.setItem(KEY, JSON.stringify(["inbox/quote.pdf"]));
  const { source } = await desk(), view = await openApp("#/desk", { source });
  const [button] = await pinButtons(view, "quote.pdf");
  expect(button.getAttribute("aria-pressed")).toBe("true");
  localStorage.clear();
  act(() => { window.dispatchEvent(new StorageEvent("storage", { key: null })); });
  expect(button.getAttribute("aria-pressed")).toBe("false");
});

test.each(['{"a":1}', "7", '"inbox/quote.pdf"', "[1,null]"])("a damaged stored value counts as no pins: %s", async (stored) => {
  localStorage.setItem(KEY, stored);
  const { source } = await desk(), view = await openApp("#/desk", { source });
  expect((await pinButtons(view, "quote.pdf"))[0].getAttribute("aria-pressed")).toBe("false");
  expect(pinned(view)).toBeNull();
});

test.each([true, false])("forgetting this device leaves no pinned or visited file name, no pinned tool and no saved lists in its storage (window %s)", async (wide) => {
  const { source } = await desk(), http = new HttpSource("web", { fetch: () => Promise.reject(new Error("no core")) });
  Object.assign(http, { read: source.read, changes: source.changes.bind(source), deskFile: source.deskFile.bind(source) });
  localStorage.setItem(TOKEN_KEY, "test-token");
  localStorage.setItem("lina-app:tool-pins", JSON.stringify(["view_7c2e91a04b6d"]));
  setWide(wide);
  window.history.replaceState(null, "", "/app/#/desk");
  const store = new Store(http, { stored: storedCopy(http) }), view = render(<App store={store} />);
  fireEvent.click((await view.findAllByRole("button", { name: `quote.pdf ${W.pinned}` }))[0]);
  act(() => navigate({ name: "file", repo: "inbox", path: "quote.pdf" }));
  act(() => navigate("#/settings/devices"));
  await act(() => store.refresh());
  const kept = () => [localStorage, sessionStorage].flatMap((storage) => Object.keys(storage).filter((key) => (key.startsWith("lina-app:stored:") && !key.endsWith(":mark")) || storage.getItem(key)!.includes("quote.pdf")).map((key) => key.replace(window.location.origin, "")));
  await waitFor(() => expect(kept().sort()).toEqual(["lina-app:desk-pins", "lina-app:paths", "lina-app:stored:"]));
  fireEvent.click(await view.findByTestId("forget-device"));
  await view.findByTestId("token-entry");
  expect(view.queryByRole("alert")).toBeNull();
  expect(kept()).toEqual([]);
  expect(localStorage.getItem("lina-app:tool-pins")).toBeNull();
  await openLink("#/settings");
  expect(kept()).toEqual([]);
});
