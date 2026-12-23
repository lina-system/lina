import { fireEvent, waitFor, within } from "@testing-library/preact";
import { expect, test } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

test("an open monitor keeps its outcomes when another device runs it", async () => {
  const view = await openApp("#/talk/ag-1/me");
  try {
    const panel = within(await view.findByTestId("side-panel"));
    fireEvent.click(await panel.findByRole("button", { name: /^반복 작업/ }));
    const [monitor] = within(await panel.findByRole("list", { name: "모니터" })).getAllByRole("listitem");
    expect(monitor.textContent).toContain("Stock below 10");
    fireEvent.click(within(monitor).getByRole("button", { name: /^Inventory/ }));
    const history = within(await panel.findByRole("list", { name: "실행 기록" }));
    const rows = () => history.getAllByRole("listitem").map((row) => row.textContent);
    expect(rows()[0]).toContain("실패");
    expect(rows()[0]).toContain("Inventory unavailable");
    expect(rows()[1]).toContain("사전 확인으로 건너뜀");
    expect(rows()[1]).not.toContain("Inventory unavailable");
    expect(rows()[2]).toContain("변경 없음");
    const before = rows();
    const other = new SyntheticSource({ scene: view.source.scene });
    const id = decodeURIComponent(location.hash.split("/").pop()!);
    expect(await other.changeAutomation("ag-1", id, "run")).toMatchObject({ ok: true });
    await waitFor(() => expect(rows().slice(1)).toEqual(before), { timeout: 3000 });
    expect(rows()[0]).not.toMatch(/실패|변경 없음|사전 확인으로 건너뜀|Inventory unavailable/);
  } finally {
    view.unmount();
  }
});

test("the open page refreshes active and completed goals from another device in order", async () => {
  const view = await openApp("#/talk/ag-1/me");
  try {
    const panel = within(await view.findByTestId("side-panel"));
    const goals = within(await panel.findByRole("list", { name: "목표" }));
    await waitFor(() => expect(goals.getAllByRole("button")).toHaveLength(2));
    const other = new SyntheticSource({ scene: view.source.scene });
    const active = other.scene.rows.find((item) => item.agent === "ag-1" && item.kind === "goal" && item.state === "running");
    if (!active) throw new Error("Missing running goal");
    await other.rename("G4", { title: "Finished review" });
    await other.rename(active.id, { title: "Current review" });
    await waitFor(() => expect(goals.getAllByRole("button").map((row) => row.textContent)).toEqual([
      expect.stringContaining("Current review"), expect.stringContaining("Finished review"),
    ]), { timeout: 3000 });
  } finally {
    view.unmount();
  }
});
