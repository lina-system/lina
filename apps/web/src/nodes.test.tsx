import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, test, vi } from "vitest";
import { NODE_INVITE_CODE, SyntheticSource } from "./data/synthetic-source";
import { machineRow } from "./fixtures/synthetic";
import { joinStep } from "./screens/nodes";
import { openApp, typeText } from "./test/helpers";
import { W } from "../../client/src/words";

afterEach(async () => {
  await act(async () => cleanup());
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const COMMAND = `lina-node join ${window.location.origin} ${NODE_INVITE_CODE}`;
const nodeRows = (view: { getAllByTestId: (id: string) => HTMLElement[] }) => view.getAllByTestId("node-row").map((r) => Array.from(r.querySelectorAll(".title, .sub, .settings-pill, button"), (cell) => cell.textContent).join("|"));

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
  test("a renewed node with old measurements waits for a report from its new registration", () => {
    const invite = { name: "새 노드", code: NODE_INVITE_CODE, expires_in: 600 };
    const renewed = { ...machineRow(invite.name, "ag-1", 1_700_000_000, 1, 0, []), reported: false };
    expect(joinStep(invite, [renewed]).kind).toBe("invited");
    expect(joinStep(invite, [{ ...renewed, reported: true }]).kind).toBe("joined");
  });
  test("a node that took its token but has not reported its machine yet keeps the sheet waiting", () => {
    const invite = { name: "새 노드", code: NODE_INVITE_CODE, expires_in: 600 }, reported = machineRow("새 노드", "ag-1", 1_700_000_000, 1, 0, []);
    expect([joinStep(invite, [{ ...reported, seenAt: null, os: null, arch: null, cpus: null, memory: null }]).kind, joinStep(invite, [reported]).kind]).toEqual(["invited", "joined"]);
  });
  test("both layouts reach nodes from their own menu", async () => {
    for (const wide of [true, false]) {
      const view = await openApp("#/talk", { wide });
      const bar = view.getByTestId(wide ? "rail" : "tab-bar");
      expect([...bar.querySelectorAll("button")].map(el => el.dataset.testid)).toEqual(wide ? ["nav-home", "nav-feed", "nav-desk", "chat-search", "nav-preferences", "nav-settings"] : ["nav-home", "nav-todos", "nav-desk", "nav-feed", "nav-settings"]);
      fireEvent.click(view.getByTestId("nav-settings"));
      fireEvent.click(await within(view.getByTestId("screen-me")).findByRole("link", { name: W.nodes }));
      await view.findByTestId("screen-nodes");
      expect(window.location.hash).toBe("#/settings/device");
      expect([...view.getByTestId(wide ? "rail" : "tab-bar").querySelectorAll<HTMLElement>("[aria-current=page]")].map(el => el.dataset.testid)).toEqual([wide ? "nav-preferences" : "nav-settings"]);
      if (wide) {
        expect(view.getByTestId("settings-menu").querySelector("[aria-current=page]")?.textContent).toBe(W.nodes);
        expect(view.queryByTestId("back")).toBeNull();
      }
      await act(async () => cleanup());
    }
  });

  test("phone join and node actions return to their parent by Back and Escape", async () => {
    const view = await openApp("#/nodes", { wide: false });
    fireEvent.click(await view.findByTestId("node-join"));
    expect(view.getByTestId("node-sheet").dataset.frame).toBe("page");
    expect(view.queryByRole("dialog")).toBeNull();
    fireEvent.click(view.getByTestId("node-close"));
    await waitFor(() => expect(view.queryByTestId("node-sheet")).toBeNull());
    fireEvent.click(view.getAllByTestId("node-row")[0].querySelector("a")!);
    fireEvent.click(await view.findByTestId("node-rename"));
    expect(view.getByTestId("node-action-sheet").dataset.frame).toBe("page");
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(view.queryByTestId("node-action-sheet")).toBeNull());
    expect(view.getByTestId("device-page")).toBeTruthy();
  });

  test.each([true, false])("one list says each work node's state and each failing tool's failure, and a row opens the node's page (wide %s)", async (wide) => {
    const view = await openApp("#/nodes", { wide });
    await waitFor(() => expect(view.getAllByTestId("node-row")).toHaveLength(3));
    expect(nodeRows(view)).toEqual(["모래톱|사용 가능 · 메모리 6 GB · 프로세서 2.5개 · GPU 0개|연결됨", "솔방울|연결됨 · 탐색 로그인 필요|탐색 로그인", "물레방아|연결 끊김 · 글결 시간 초과"]);
    expect(view.getByTestId("screen-nodes").querySelectorAll("ul")).toHaveLength(1);
    expect(view.queryByTestId("nodes-summary") !== null).toBe(wide);
    expect(view.getAllByTestId("node-row")[0].querySelector("a")!.getAttribute("aria-label")).toBe("모래톱 · 사용 가능 · 메모리 6 GB · 프로세서 2.5개 · GPU 0개");
    fireEvent.click(view.getAllByTestId("node-row")[1].querySelector("a")!);
    expect(window.location.hash).toBe("#/settings/device/%EC%86%94%EB%B0%A9%EC%9A%B8");
  });

  test("a node that takes no work, a full disk, a failing tool and a node without a report are each told in the row", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), [first, second, third] = source.scene.devices.nodes, live = first.live!;
    source.settingsPatchedElsewhere({ devices: { nodes: { [first.name]: { off: true } } } });
    Object.assign(second, { live: { ...live, disk_mib: 0 } });
    Object.assign(third, { reported: false });
    const failing = second.tools.find(({ state }) => state === "failing")!;
    source.scene.devices.nodes.push({ ...structuredClone(first), name: "등대", live: { ...live, pressure: "drain" }, tools: [{ ...structuredClone(failing), failure: { ...failing.failure!, kind: "timeout" } }] });
    const view = await openApp("#/nodes", { source });
    await waitFor(() => expect(view.getAllByTestId("node-row")).toHaveLength(4));
    const room = "메모리 6 GB · 프로세서 2.5개 · GPU 0개";
    expect(nodeRows(view)).toEqual([
      `모래톱|배정 꺼짐 · 연결됨 · ${room}|연결됨`, `솔방울|디스크 공간 확인 필요 · 탐색 로그인 필요 · ${room}|탐색 로그인`,
      `등대|배정 중단 · 탐색 시간 초과 · ${room}|연결됨`, `물레방아|${W.nodeWaiting}`,
    ]);
  });

  test.each([true, false])("a node's own page says how much it runs of its limit and whether it takes work (wide %s)", async (wide) => {
    const view = await openApp(device("모래톱"), { wide }), load = await view.findByTestId("node-load");
    expect(load.textContent).toBe(`${W.nodeLoad}2 / 2`);
    expect(view.getByRole("switch", { name: W.takesWork }).getAttribute("aria-checked")).toBe("true");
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
    await waitFor(() => expect(nodeRows(view)).toContain(`새 노드|${W.nodeWaiting}`));
    fireEvent.click(view.getByTestId("node-copy"));
    await waitFor(() => expect(written).toEqual([COMMAND]));
    await act(async () => source.nodeJoins("새 노드"));
    await waitFor(() => expect(view.getByTestId("node-sheet").dataset.step).toBe("joined"), { timeout: 3000 });
    expect([view.getByTestId("node-joined").textContent, view.getByTestId("node-measured").textContent]).toEqual([`새 노드 · ${W.nodeJoined}`, "리눅스 · x86_64 · 프로세서 8개 · 메모리 16 GB · GPU 0개"]);
    expect(nodeRows(view)).toContain("새 노드|연결됨|연결됨");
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

const device = (name: string) => `#/settings/device/${encodeURIComponent(name)}`;
async function openNode(name: string, source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) })) {
  const view = await openApp(device(name), { source });
  await waitFor(() => expect(view.getByTestId("node-name").textContent).toContain(name));
  return { view, source };
}
const sheetOf = (view: Awaited<ReturnType<typeof openNode>>["view"]) => view.getByTestId("node-action-sheet");
const typeName = (view: Awaited<ReturnType<typeof openNode>>["view"], name: string) => typeText(within(sheetOf(view)).getByLabelText(W.nodeName) as HTMLInputElement, name);

describe("change a node from its page", () => {
  test("a new name is saved trimmed and the page moves to the new name's address", async () => {
    const { view, source } = await openNode("솔방울");
    const spy = vi.spyOn(source, "updateNode");
    fireEvent.click(view.getByTestId("node-rename"));
    typeName(view, " 잣송이 ");
    fireEvent.click(view.getByTestId("node-save"));
    await waitFor(() => expect(window.location.hash).toBe(device("잣송이")));
    expect(spy).toHaveBeenCalledExactlyOnceWith("솔방울", { name: "잣송이" });
    await waitFor(() => expect(view.getByTestId("node-name").textContent).toContain("잣송이"));
    expect(view.queryByTestId("node-action-sheet")).toBeNull();
  });

  test("a new name with a slash opens that node's page, not the page of a node named like its first part", async () => {
    const { view } = await openNode("솔방울");
    fireEvent.click(view.getByTestId("node-rename"));
    typeName(view, "모래톱/둘");
    fireEvent.click(view.getByTestId("node-save"));
    await waitFor(() => expect(view.getByTestId("node-name").textContent).toContain("모래톱/둘"));
    expect([view.getAllByTestId("node-name"), view.getByTestId("screen-title").textContent]).toEqual([[expect.anything()], "모래톱/둘"]);
  });

  test.each(["모래톱/", "/둘//셋"])("a new name %s keeps its slashes in the address, the page and the list's link", async (name) => {
    const { view } = await openNode("솔방울");
    fireEvent.click(view.getByTestId("node-rename"));
    typeName(view, name);
    fireEvent.click(view.getByTestId("node-save"));
    await waitFor(() => expect(window.location.hash).toBe(device(name)));
    await waitFor(() => expect(view.getByTestId("screen-title").textContent).toBe(name));
    expect(view.getByTestId("node-name").textContent).toContain(name);
    await act(async () => { window.location.hash = "#/nodes"; });
    await waitFor(() => expect(view.getAllByTestId("node-row").flatMap((r) => [...r.querySelectorAll("a")].map((a) => a.getAttribute("href")))).toContain(device(name)));
  });

  test("Escape closes a sheet over the node's page and leaves the page open", async () => {
    const { view } = await openNode("솔방울");
    fireEvent.click(view.getByTestId("node-remove"));
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(view.queryByTestId("node-action-sheet")).toBeNull());
    expect([window.location.hash, view.queryByTestId("node-name") !== null]).toEqual([device("솔방울"), true]);
  });

  test("while the core has not answered, the sheet does not close and sends nothing twice", async () => {
    const { view, source } = await openNode("솔방울");
    let answer!: () => void;
    const gate = new Promise<void>((resolve) => { answer = resolve; }), real = source.removeNode.bind(source);
    const spy = vi.spyOn(source, "removeNode").mockImplementation(async (name, renew) => { await gate; return real(name, renew); });
    fireEvent.click(view.getByTestId("node-renew"));
    typeName(view, "솔방울");
    await act(async () => { fireEvent.click(view.getByTestId("node-confirm")); });
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(view.getByTestId("node-confirm"));
    expect([(view.getByTestId("node-close") as HTMLButtonElement).disabled, view.getByTestId("node-action-sheet").dataset.step, spy.mock.calls.length]).toEqual([true, "renew", 1]);
    await act(async () => answer());
    await waitFor(() => expect(view.getByTestId("node-command").textContent).toBe(COMMAND));
  });

  test("the keeper is chosen from the agents and the row shows the chosen agent", async () => {
    const { view, source } = await openNode("솔방울");
    const node = source.scene.devices.nodes.find((n) => n.name === "솔방울")!, other = source.scene.agents.agents.find((a) => a.id !== node.keeper)!;
    fireEvent.click(view.getByTestId("node-keeper-edit"));
    fireEvent.click(within(sheetOf(view)).getByRole("radio", { name: other.name }));
    await waitFor(() => expect(view.queryByTestId("node-action-sheet")).toBeNull());
    expect(view.getByTestId("node-keeper").textContent).toBe(`${W.nodeKeeper}${other.name}${W.edit}`);
    expect(node.keeper).toBe(other.id);
  });

  test("a new token waits for the node's name, then shows the single-use join command until the node joins again", async () => {
    const { view, source } = await openNode("솔방울");
    const spy = vi.spyOn(source, "removeNode");
    fireEvent.click(view.getByTestId("node-renew"));
    expect(view.getByTestId("node-confirm-text").textContent).toBe(`솔방울 · ${W.nodeRenew}`);
    const confirm = view.getByTestId("node-confirm") as HTMLButtonElement;
    expect(confirm.disabled).toBe(true);
    typeName(view, "솔방");
    expect(confirm.disabled).toBe(true);
    typeName(view, "솔방울");
    fireEvent.click(confirm);
    await waitFor(() => expect(view.getByTestId("node-command").textContent).toBe(COMMAND));
    expect(spy).toHaveBeenCalledExactlyOnceWith("솔방울", true);
    await waitFor(() => expect(view.getByTestId("node-sheet").dataset.step).toBe("invited"));
    await act(async () => source.nodeJoins("솔방울"));
    await waitFor(() => expect(view.getByTestId("node-sheet").dataset.step).toBe("joined"));
  });

  test("removal waits for the node's name and returns to the nodes list without the node", async () => {
    const { view, source } = await openNode("솔방울");
    const spy = vi.spyOn(source, "removeNode");
    fireEvent.click(view.getByTestId("node-remove"));
    expect(view.getByTestId("node-confirm-text").textContent).toBe(`솔방울 · ${W.nodeRemove}`);
    expect((view.getByTestId("node-confirm") as HTMLButtonElement).disabled).toBe(true);
    typeName(view, "솔방울");
    fireEvent.click(view.getByTestId("node-confirm"));
    await waitFor(() => expect(window.location.hash).toBe("#/nodes"));
    expect(spy).toHaveBeenCalledExactlyOnceWith("솔방울", false);
    await waitFor(() => expect(view.getAllByTestId("node-row")).toHaveLength(2));
    expect(nodeRows(view).some((r) => r?.startsWith("솔방울"))).toBe(false);
  });

  test("a node waiting to join opens from the list and offers the same changes", async () => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const node = source.scene.devices.nodes.find((n) => n.name === "모래톱")!;
    node.joined = false;
    const view = await openApp("#/nodes", { source });
    await waitFor(() => expect(nodeRows(view)).toContain(`모래톱|${W.nodeWaiting}`));
    fireEvent.click(view.getAllByTestId("node-row").find((r) => r.textContent?.startsWith("모래톱"))!.querySelector("a")!);
    expect(window.location.hash).toBe(device("모래톱"));
    await waitFor(() => expect(view.getByTestId("node-name").textContent).toContain("모래톱"));
    expect(["node-rename", "node-keeper-edit", "node-renew", "node-remove"].map((id) => (view.getByTestId(id) as HTMLButtonElement).disabled)).toEqual([false, false, false, false]);
  });

  test.each([
    ["403 not_owner_device", W.settingsReadOnly, (s: SyntheticSource) => { Object.assign(s.scene.settings, { writable: false }); }, "잣송이"],
    ["404 node_not_found", W.notFound, (s: SyntheticSource) => { s.scene.devices.nodes = s.scene.devices.nodes.filter((n) => n.name !== "솔방울"); }, "잣송이"],
    ["409 node_exists", W.errNameTaken, () => undefined, "모래톱"],
    ["400 invalid_name", W.errNodeName, () => undefined, "가".repeat(65)],
  ])("a rename the core refuses with %s says so in words and stays on the page", async (_, words, refuse, name) => {
    const { view, source } = await openNode("솔방울");
    refuse(source);
    fireEvent.click(view.getByTestId("node-rename"));
    typeName(view, name);
    fireEvent.click(view.getByTestId("node-save"));
    await waitFor(() => expect(within(sheetOf(view)).getByTestId("write-error").textContent).toBe(words));
    expect(window.location.hash).toBe(device("솔방울"));
  });

  test("a keeper the core does not know answers 400 invalid_keeper in words", async () => {
    const { view, source } = await openNode("솔방울");
    vi.spyOn(source, "updateNode").mockResolvedValue({ ok: false, status: 400, detail: "no agent has this keeper ID", code: "invalid_keeper" });
    fireEvent.click(view.getByTestId("node-keeper-edit"));
    fireEvent.click(within(sheetOf(view)).getAllByRole("radio").find((r) => r.getAttribute("aria-checked") === "false")!);
    await waitFor(() => expect(within(sheetOf(view)).getByTestId("write-error").textContent).toBe(W.errNoAgent));
  });

  test("a removal of a node already gone answers 404 in words and the sheet stays open", async () => {
    const { view, source } = await openNode("솔방울");
    fireEvent.click(view.getByTestId("node-remove"));
    source.scene.devices.nodes = source.scene.devices.nodes.filter((n) => n.name !== "솔방울");
    typeName(view, "솔방울");
    fireEvent.click(view.getByTestId("node-confirm"));
    await waitFor(() => expect(within(sheetOf(view)).getByTestId("write-error").textContent).toBe(W.notFound));
    expect(window.location.hash).toBe(device("솔방울"));
  });
});
