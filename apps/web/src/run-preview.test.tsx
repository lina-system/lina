import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import { useEffect, useState } from "preact/hooks";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { Run, TaskItem } from "../../client/src/api/client";
import { routesFor } from "../../client/src/data/live";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { PreviewAction } from "./screens/run-preview";
import { ActionsCtx, useActionsFor } from "./ui/actions";
import { Ctx, type AppContext } from "./ui/parts";
import { W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const task = (source: SyntheticSource, id: string) => source.scene.rows.find((r): r is TaskItem => r.kind === "task" && r.id === id)!;

function Host({ store, item, run }: { store: Store; item: TaskItem; run: Run }) {
  const actions = useActionsFor(store), [, setTick] = useState(0);
  useEffect(() => store.subscribe(() => setTick((v) => v + 1)), [store]);
  return (
    <Ctx.Provider value={{ store } as unknown as AppContext}>
      <ActionsCtx.Provider value={actions}><div data-testid="host"><PreviewAction item={item} run={run} /></div></ActionsCtx.Provider>
    </Ctx.Provider>
  );
}

async function show(source: SyntheticSource, id: string, attempt?: number) {
  const store = new Store(source), item = task(source, id), runs = item.task.runs;
  const run = runs.find((r) => r.attempt === attempt) ?? runs[runs.length - 1];
  store.want([["previews"]]);
  await waitFor(() => expect(store.get("previews")).toBeDefined());
  return { run, view: render(<Host store={store} item={item} run={run} />) };
}

function stubTab() {
  const tab = { opener: {} as unknown, location: { replace: vi.fn() }, close: vi.fn() };
  const opened = vi.fn((url?: string, _target?: string, _features?: string) => (url === "about:blank" ? tab : null));
  vi.stubGlobal("open", opened);
  return { tab, opened };
}

describe("a running run's web result at one short-lived address (lina#601)", () => {
  test("a run a node offers opens its address in a new tab that cannot reach back to the app", async () => {
    const { tab, opened } = stubTab();
    const { run, view } = await show(new SyntheticSource({}), "k-102");
    expect(view.getByTestId("preview-open").textContent).toBe(W.previewOpen);
    fireEvent.click(view.getByTestId("preview-open"));
    await waitFor(() => expect(tab.location.replace).toHaveBeenCalledWith(`/preview/${run.run}/`));
    expect(opened).toHaveBeenCalledTimes(1);
    expect(tab.opener).toBeNull();
    expect(view.queryByTestId("write-error")).toBeNull();
  });

  test("nothing is drawn for a run that is not running or that no node offers", async () => {
    const stopped = await show(new SyntheticSource({}), "k-103");
    expect(stopped.run.state).not.toBe("running");
    expect(stopped.view.getByTestId("host").innerHTML).toBe("");
    stopped.view.unmount();

    const source = new SyntheticSource({}), read = source.read.bind(source);
    vi.spyOn(source, "read").mockImplementation(((name, id) => (name === "previews" ? Promise.resolve({ kind: "data", data: { previews: [] }, at: 0 }) : read(name, id))) as SyntheticSource["read"]);
    const unoffered = await show(source, "k-102");
    expect(unoffered.run.state).toBe("running");
    expect(unoffered.view.getByTestId("host").innerHTML).toBe("");
  });

  test("an address the core no longer gives closes the tab and says the preview is closed", async () => {
    const { tab } = stubTab();
    const source = new SyntheticSource({});
    vi.spyOn(source, "openPreview").mockResolvedValueOnce({ ok: false, status: 404, detail: "no node offers this run's preview", code: "not_offered" });
    const { view } = await show(source, "k-102");
    fireEvent.click(view.getByTestId("preview-open"));
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe(W.previewClosed));
    expect(tab.close).toHaveBeenCalled();
    expect(tab.location.replace).not.toHaveBeenCalled();
  });

  test("a preview that opens or closes reloads the list of previews, not the items", () => {
    const store = { readIds: () => [] as string[], wantedIds: () => [] as string[] };
    expect(routesFor([{ source: "goals", kind: "preview", id: "r-1", at: 0 }], store)).toEqual([["previews"]]);
  });
});
