import { expect, test, vi } from "vitest";
import { agentFinalItems } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import { Live } from "../../client/src/data/live";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";

test("a routine change reaches a second reader and stays with its agent", async () => {
  const source = new SyntheticSource(), store = new Store(source);
  const other = new SyntheticSource({ scene: source.scene });
  const stop = new Live(store).start();
  const routine = () => store.get("automations", "ag-1")?.automations[0];
  try {
    store.want([["automations", "ag-1"], ["automations", "ag-2"]]);
    await vi.waitFor(() => expect(routine()?.state).toBe("on"));
    await vi.waitFor(() => expect(store.live).toBe("open"));
    const id = routine()?.id;
    if (!id) throw new Error("missing routine");
    expect(await other.changeAutomation("ag-2", id, "pause")).toMatchObject({ ok: false, status: 404 });
    expect(await other.changeAutomation("ag-1", id, "pause")).toMatchObject({ ok: true });
    await vi.waitFor(() => expect(routine()).toMatchObject({ state: "off", next_run: null }), { timeout: 3000 });
    expect(store.get("automations", "ag-2")?.automations).toEqual([]);
    store.want([]);
    stop();
    await other.changeAutomation("ag-1", id, "resume");
    store.want([["automations", "ag-1"]]);
    await vi.waitFor(() => expect(routine()?.state).toBe("on"));
  } finally {
    stop();
  }
});

test("recent goals are limited after selecting the agent", async () => {
  const source = new SyntheticSource({ manyFinished: true });
  const id = agentFinalItems("ag-1");
  const result = await source.read("items", id);
  if (result.kind !== "data") throw new Error("missing recent work");
  expect(result.data.items.length).toBeGreaterThan(0);
  expect(result.data.items.length).toBeLessThanOrEqual(50);
  for (const item of result.data.items) {
    expect(item.kind).toBe("goal");
    expect(item.doer ?? item.agent).toBe("ag-1");
  }
  const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(Response.json({ items: [] }));
  const http = new HttpSource("web", { fetch, token: () => null });
  await http.read("items", agentFinalItems("agent one"));
  expect(fetch.mock.calls[0][0]).toBe("/api/lina/goals/items?agent=agent%20one&final=true&kind=goal&limit=50");
});
