import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { W } from "../../client/src/words";
import { App } from "./app";
import { CITED, type CitedScript } from "./data/synthetic-cited";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp, setWide } from "./test/helpers";

afterEach(async () => {
  await act(async () => cleanup());
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.body.innerHTML = "";
  localStorage.clear();
});

const [dated, undated] = CITED;

async function open(cited: CitedScript = "demo") {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), cited });
  const view = await openApp("#/talk/ag-1", { source });
  await waitFor(() => expect(view.getAllByTestId("talk-reply").length).toBeGreaterThan(CITED.length));
  const panel = () => within(view.getByTestId("side-panel"));
  const press = () => fireEvent.click(view.getAllByTestId("source-line")[0]);
  return { source, view, panel, press };
}

test("only an answer with a link carries the line, and line and passage have a date only when it is known", async () => {
  const { view, panel } = await open();
  const lines = view.getAllByTestId("talk-reply").map((reply) => within(reply).queryAllByTestId("source-line").map((line) => line.textContent));
  expect(lines).toEqual([[], ["Release checklist for small teams · 2026.12.12"], [undated.link.name]]);
  expect(view.getAllByTestId("talk-mine").every((mine) => !within(mine).queryByTestId("source-line"))).toBe(true);
  fireEvent.click(view.getAllByTestId("source-line")[1]);
  const passage = await panel().findByTestId("cited-passage");
  expect(passage.querySelector("blockquote")?.textContent).toBe(undated.text);
  expect(passage.querySelector("time")).toBeNull();
});

test("the line opens the passage above the agent's page and Back leaves that page", async () => {
  const { view, panel, press } = await open();
  press();
  const passage = await panel().findByTestId("cited-passage");
  expect(window.location.hash).toBe(`#/talk/ag-1/sources/${dated.link.span}`);
  expect(panel().getByTestId("side-title").textContent).toBe(W.source);
  expect(passage.querySelector("blockquote")?.textContent).toBe(dated.text);
  expect(passage.querySelector("time")?.getAttribute("datetime")).toBe(dated.link.published);
  expect(view.getByTestId("agent-talk")).toBeTruthy();
  fireEvent.click(panel().getByTestId("side-back"));
  await panel().findByTestId("side-agent");
  expect(panel().queryByTestId("cited-passage")).toBeNull();
});

test("opening a passage shows that it loads, that it is not found, or that the read failed", async () => {
  const loading = await open("loading");
  loading.press();
  await loading.panel().findByText(W.loading);
  loading.view.unmount();

  const missing = await open("missing");
  missing.press();
  expect((await missing.panel().findByTestId("cited-problem")).textContent).toBe(W.notFound);
  missing.view.unmount();

  const failed = await open("failed");
  failed.press();
  expect((await failed.panel().findByTestId("cited-problem")).textContent).toContain(W.sourceReadFailed);
  fireEvent.click(failed.panel().getByRole("button", { name: W.retry }));
  await failed.panel().findByTestId("cited-passage");
});

test("a source taken back leaves no passage, line or old address that opens it", async () => {
  const { source, view, panel, press } = await open();
  press();
  await panel().findByTestId("cited-passage");
  act(() => source.revokeCited("ag-1", dated.link.span));
  await waitFor(() => expect(panel().queryByTestId("cited-passage")).toBeNull());
  expect(panel().getByTestId("cited-problem").textContent).toBe(W.notFound);
  await waitFor(() => expect(view.getAllByTestId("source-line").map((line) => line.textContent)).toEqual([undated.link.name]));
  expect(view.container.textContent).not.toContain(dated.text);
  expect(view.container.textContent).not.toContain(dated.link.name);
});

test("a source taken back before the first connection leaves no open passage once the stream opens at the tail", async () => {
  setWide();
  window.history.replaceState(null, "", `/app/#/talk/ag-1/sources/${dated.link.span}`);
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000), cited: "demo", live: "down" });
  const view = render(<App store={new Store(source)} />);
  await view.findByTestId("cited-passage");
  act(() => source.revokeCited("ag-1", dated.link.span));
  expect(source.stream.some((connection) => connection.open)).toBe(false);
  source.setStreamDown(false);
  act(() => { window.dispatchEvent(new Event("online")); });
  await waitFor(() => expect(source.stream.at(-1)?.first).toBe("tail"));
  await waitFor(() => expect(view.queryByTestId("cited-passage")).toBeNull());
  expect(view.getByTestId("cited-problem").textContent).toBe(W.notFound);
});

test("the core's client has no link and no passage, and asks for neither", async () => {
  const fetch = vi.fn();
  vi.stubGlobal("fetch", fetch);
  const source = new HttpSource("web");
  expect(source.sourceLink("ag-1", dated.message)).toBeUndefined();
  expect(await source.citedPassage("ag-1", dated.link.span)).toEqual({ kind: "unbuilt", issue: "lina#153" });
  expect(fetch).not.toHaveBeenCalled();
});
