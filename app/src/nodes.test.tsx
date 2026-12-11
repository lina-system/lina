import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { NODE_INVITE_CODE, SyntheticSource } from "./data/synthetic-source";
import { machineRow } from "./fixtures/synthetic";
import { joinStep } from "./screens/nodes";
import { openApp, typeText } from "./test/helpers";
import { W } from "./words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const COMMAND = `lina-node join ${window.location.origin} ${NODE_INVITE_CODE}`;
const nodeRows = (view: { getAllByTestId: (id: string) => HTMLElement[] }) => view.getAllByTestId("node-row").map((r) => r.textContent);

async function openSheet(source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  const view = await openApp("#/nodes", { source });
  await waitFor(() => expect(view.getAllByTestId("node-row").length).toBeGreaterThan(0));
  fireEvent.click(view.getByTestId("node-join"));
  return { view, source, sheet: view.getByTestId("node-sheet") };
}

const invite = async (view: Awaited<ReturnType<typeof openSheet>>["view"], name: string) => {
  typeText(view.getByLabelText(W.nodeName) as HTMLInputElement, name);
  fireEvent.click(view.getByTestId("node-invite"));
};

describe("nodes screen", () => {
  test("a node that took its token but has not reported its machine yet keeps the sheet waiting", () => {
    const invite = { name: "새 노드", code: NODE_INVITE_CODE, expires_in: 600 }, reported = machineRow("새 노드", "ag-1", 1_700_000_000, 1, 0, []);
    expect([joinStep(invite, [{ ...reported, seenAt: null, os: null, arch: null, cpus: null, memory: null }]).kind, joinStep(invite, [reported]).kind]).toEqual(["invited", "joined"]);
  });
  test("the sidebar footer holds Desk, nodes and settings in that order, and the nodes row opens the screen at both widths", async () => {
    for (const wide of [true, false]) {
      const view = await openApp("#/talk", { wide });
      const foot = view.getByTestId("sidebar-foot");
      expect([...foot.querySelectorAll("li")].map((li) => li.getAttribute("data-testid"))).toEqual(["nav-desk", "nav-nodes", "nav-settings"]);
      fireEvent.click(within(foot).getByRole("link", { name: W.nodes }));
      await waitFor(() => expect(view.getByTestId("screen-nodes")).toBeTruthy());
      expect(window.location.hash).toBe("#/nodes");
      if (wide) expect(view.getByTestId("nav-nodes").classList.contains("is-current")).toBe(true);
      await act(async () => cleanup());
    }
  });

  test("lists the work nodes with their connection and each failing tool's failure, and a row opens the node's page", async () => {
    const view = await openApp("#/nodes");
    await waitFor(() => expect(view.getAllByTestId("node-row")).toHaveLength(3));
    expect(nodeRows(view)).toEqual(["모래톱연결됨", "솔방울연결됨 · 탐색 로그인 필요", "물레방아연결 끊김 · 글결 시간 초과"]);
    fireEvent.click(view.getAllByTestId("node-row")[1].querySelector("a")!);
    expect(window.location.hash).toBe("#/settings/device/%EC%86%94%EB%B0%A9%EC%9A%B8");
  });
});

describe("join a node", () => {
  test("a name is invited, the command with the code is shown and copied, and the sheet turns joined with what the node measured", async () => {
    const written: string[] = [];
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText: (text: string) => { written.push(text); return Promise.resolve(); } } });
    const { view, source } = await openSheet();
    const spy = vi.spyOn(source, "inviteNode");
    await invite(view, " 새 노드 ");
    await waitFor(() => expect(view.getByTestId("node-command").textContent).toBe(COMMAND));
    expect(spy).toHaveBeenCalledExactlyOnceWith("새 노드");
    expect(view.getByTestId("node-waiting").textContent).toBe(`${W.nodeWaiting} · ${W.nodeValid("10분")}`);
    await waitFor(() => expect(nodeRows(view)).toContain(`새 노드${W.nodeWaiting}`));
    fireEvent.click(view.getByTestId("node-copy"));
    await waitFor(() => expect(written).toEqual([COMMAND]));
    await act(async () => source.nodeJoins("새 노드"));
    await waitFor(() => expect(view.getByTestId("node-sheet").dataset.step).toBe("joined"), { timeout: 3000 });
    expect([view.getByTestId("node-joined").textContent, view.getByTestId("node-measured").textContent]).toEqual([`새 노드 · ${W.nodeJoined}`, "리눅스 · x86_64 · 프로세서 8개 · 메모리 16 GB · GPU 0개"]);
    expect(nodeRows(view)).toContain("새 노드연결됨");
  });

  test("the route's refusal is shown in words and the sheet stays on the name", async () => {
    const { view } = await openSheet();
    await invite(view, "솔방울");
    await waitFor(() => expect(view.getByTestId("write-error").textContent).toBe(W.errNodeExists));
    expect(view.getByTestId("node-sheet").dataset.step).toBe("naming");
    expect(view.queryByTestId("node-command")).toBeNull();
  });

  test("the sheet closes with Escape and with its close button", async () => {
    const { view } = await openSheet();
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(view.queryByTestId("node-sheet")).toBeNull());
    fireEvent.click(view.getByTestId("node-join"));
    fireEvent.click(view.getByTestId("node-close"));
    expect(view.queryByTestId("node-sheet")).toBeNull();
  });
});
