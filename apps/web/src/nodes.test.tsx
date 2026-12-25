import { act, cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, describe, expect, onTestFinished, test, vi } from "vitest";
import { NODE_INVITE_CODE, SyntheticSource } from "./data/synthetic-source";
import { machineRow } from "./fixtures/synthetic";
import { joinStep } from "./screens/nodes";
import { FAKE_TIMERS, openApp, typeText } from "./test/helpers";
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

  test.each([
    ["a missing", undefined, true],
    ["a zero", 0, true],
    ["a measured", 65536, false],
  ])("%s disk space decides whether the node row warns about the disk", async (_, disk, warns) => {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    source.scene.devices.nodes[0].live!.disk_mib = disk;
    const view = await openApp("#/nodes", { source });
    const [row] = await view.findAllByTestId("node-row");
    expect(row.querySelector(".sub")!.textContent!.startsWith(warns ? W.nodeDisk : W.nodePressure.ok)).toBe(true);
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

describe("a node's state and measured facts", () => {
  type Node = SyntheticSource["scene"]["devices"]["nodes"][number];
  async function openWith(name: string, change: (node: Node) => void = () => undefined) {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    change(source.scene.devices.nodes.find((n) => n.name === name)!);
    return (await openNode(name, source)).view;
  }
  type View = Awaited<ReturnType<typeof openWith>>;
  const rowsOf = (view: View, group: string) => Object.fromEntries(within(view.getByTestId(group)).getAllByTestId("row").map((row) => {
    const [title, ...rest] = Array.from(row.querySelectorAll(".title, .sub, .settings-value, .settings-pill"), (part) => part.textContent);
    return [title, rest.join(" | ")];
  }));
  const live = (disk_mib?: number): NonNullable<Node["live"]> => ({ avail_memory_mib: 4096, avail_cpus: 2, free_gpus: [], pressure: "ok", build_runs: 0, unrealized_memory_mib: 0, disk_mib });

  test("a connected node shows its connection, failing tool and last contact in one line, and each measured value with its state", async () => {
    const view = await openWith("솔방울", (node) => { node.live = live(40 * 1024); });
    expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 탐색 로그인 필요 · 마지막 확인 방금");
    expect(rowsOf(view, "node-facts")).toEqual({ 운영체제: "macOS", 아키텍처: "aarch64", "할당 방식": "기기 전체", "작업 조건": "macOS 작업만", "여유 공간": "40 GB | 사용 가능" });
    expect(rowsOf(view, "node-permissions")).toEqual({ "화면 기록": "허용됨", "화면 제어": "거부됨", 브라우저: "확인 안 됨", "도구 접근": "글결 정상 · 탐색 로그인 필요" });
    expect(view.getByTestId("device-page").textContent).not.toContain("마지막 값");
  });

  test.each([[true, "허용됨"], [false, "거부됨"], [null, "확인 안 됨"]])("a permission the core gives as %s reads %s", async (granted, word) => {
    const view = await openWith("모래톱", (node) => { node.grants = { screenRecording: granted, accessibility: granted, browser: granted }; });
    expect(rowsOf(view, "node-permissions")).toMatchObject({ "화면 기록": word, "화면 제어": word, 브라우저: word });
  });

  test.each([["container_slots", "컨테이너 슬롯"], ["account_slots", "계정 슬롯"], ["whole_device", "기기 전체"], [null, "확인 안 됨"]] as const)("the allocation %s reads %s", async (allocation, word) => {
    const view = await openWith("모래톱", (node) => { node.allocation = allocation; });
    expect(rowsOf(view, "node-facts")["할당 방식"]).toBe(word);
  });

  test("a node whose core says nothing about permissions or allocation has neither checked", async () => {
    const view = await openWith("모래톱", (node) => { delete node.grants; delete node.allocation; });
    expect(rowsOf(view, "node-permissions")).toMatchObject({ "화면 기록": "확인 안 됨", "화면 제어": "확인 안 됨", 브라우저: "확인 안 됨" });
    expect(rowsOf(view, "node-facts")["할당 방식"]).toBe("확인 안 됨");
  });

  test.each([["no capacity report", undefined], ["a capacity report without free space", live()]])("%s reads as not measured, never as usable space", async (_, report) => {
    const view = await openWith("모래톱", (node) => { node.live = report; node.lastReport!.live = report; });
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("측정 안 됨");
    expect(view.getByTestId("device-room").textContent?.includes("남은 자원 측정 안 됨")).toBe(report === undefined);
  });

  test("a node whose free space was never measured is told to check its disk, on its page and in the list, and never called usable", async () => {
    const view = await openWith("모래톱", (node) => { node.live = live(); });
    const pill = view.getByTestId("device-room").querySelector(".settings-pill")!;
    expect([pill.textContent, pill.className.includes("done")]).toEqual(["디스크 공간 확인 필요", false]);
    expect(view.getByTestId("device-room").textContent).toContain("여유 공간 측정 안 됨");
    await act(async () => { window.location.hash = "#/nodes"; });
    const row = await waitFor(() => { const found = view.getAllByTestId("node-row").find((each) => each.textContent?.includes("모래톱")); if (!found) throw new Error("no row"); return found; });
    expect(row.textContent).toContain("여유 공간 측정 안 됨");
    expect(row.textContent).not.toContain("사용 가능");
  });

  test("a node whose running tasks hold its space waits for them and is not told to check its disk", async () => {
    const view = await openWith("모래톱", (node) => { node.live = { ...live(2 * 1024), build_runs: 3 }; });
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("2 GB | 배정 대기");
    expect(view.getByTestId("device-room").querySelector(".settings-pill")?.textContent).toBe("배정 대기");
  });

  describe("a page left open", () => {
    afterEach(() => { vi.useRealTimers(); });
    const NODE = "모래톱", seconds = () => Math.floor(Date.now() / 1000);
    let visibility: DocumentVisibilityState = "visible";
    afterEach(() => { visibility = "visible"; Reflect.deleteProperty(document, "visibilityState"); });
    const pass = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    const go = async (hash: string) => {
      const arrived = new Promise((resolve) => window.addEventListener("hashchange", resolve, { once: true }));
      await act(async () => { window.location.hash = hash; await arrived; });
      await pass(1000);
    };
    const show = (state: DocumentVisibilityState) => act(async () => { visibility = state; document.dispatchEvent(new Event("visibilitychange")); });

    /** Answers as the core does: "unchanged" while no node's record differs, however much time has passed. */
    function coreLike(reporting: readonly string[] = []) {
      vi.useFakeTimers(FAKE_TIMERS);
      Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
      const source = new SyntheticSource({ now: seconds() }), read = source.read.bind(source), devices = source.scene.devices, core = { source, reads: 0, held: null as Promise<void> | null };
      // A stream that reopens where it stopped brings no node news.
      source.changes = (_since, handlers) => {
        void Promise.resolve().then(() => handlers.message({ cursor: "1", events: [] }));
        return { close: () => undefined };
      };
      let answered = "";
      const report = (node: Node) => { node.seenAt = seconds(); node.lastReport = { ...node.lastReport, at: node.seenAt }; };
      for (const node of devices.nodes) report(node);
      devices.silentAfter = 10 * 60;
      source.read = (async (...asked: Parameters<typeof read>) => {
        if (asked[0] !== "devices") return read(...asked);
        core.reads += 1;
        if (core.held) await core.held;
        const at = seconds();
        for (const node of devices.nodes) if (reporting.includes(node.name)) report(node);
        const nodes = JSON.stringify(devices.nodes);
        if (nodes === answered) return { kind: "unchanged", at };
        answered = nodes;
        return { kind: "data", at, data: { ...devices, at, nodes: JSON.parse(nodes) } };
      }) as typeof source.read;
      return core;
    }

    test.each([
      ["keeps the last contact of a node that goes on reporting", [NODE], "연결됨 · 마지막 확인 방금"],
      ["shows that a node went silent while another reports", ["솔방울"], "연결 끊김 · 마지막 확인 20분 전"],
      ["shows that a node went silent when no node reports", [], "연결 끊김 · 마지막 확인 20분 전"],
    ])("%s", async (_, reporting, status) => {
      const view = await openApp(device(NODE), { source: coreLike(reporting).source });
      await waitFor(() => expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 방금"));
      await pass(9 * 60_000);
      expect(view.getByTestId("node-status").textContent).toBe(reporting.includes(NODE) ? status : "연결됨 · 마지막 확인 9분 전");
      await pass(11 * 60_000);
      expect(view.getByTestId("node-status").textContent).toBe(status);
      expect(view.getByTestId("device-page").textContent?.includes("사용 가능")).toBe(reporting.includes(NODE));
    });

    test("a node counts as disconnected after the wait the core gives, and not before", async () => {
      const { source } = coreLike();
      source.scene.devices.silentAfter = 31 * 60;
      const view = await openApp(device(NODE), { source });
      await waitFor(() => expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 방금"));
      await pass(30 * 60_000);
      expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 30분 전");
      await pass(3 * 60_000);
      expect(view.getByTestId("node-status").textContent).toBe("연결 끊김 · 마지막 확인 33분 전");
    });

    test.each([["#/nodes", "node-row"], ["#/settings/devices", "devices-work"]])("%s also shows that a node went silent", async (hash, testid) => {
      const view = await openApp(hash, { source: coreLike().source }), line = () => view.getAllByTestId(testid).find((row) => row.textContent?.includes(NODE))?.textContent;
      await waitFor(() => expect(line()).toBeTruthy());
      expect(line()).not.toContain("연결 끊김");
      await pass(20 * 60_000);
      expect(line()).toContain("연결 끊김");
      expect(line()).not.toContain("사용 가능");
    });

    test("a page opened on an old reading reads at once", async () => {
      const view = await openApp(device(NODE), { source: coreLike().source });
      await waitFor(() => expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 방금"));
      await go("#/settings/history");
      await pass(20 * 60_000);
      await go(device(NODE));
      expect(view.getByTestId("node-status").textContent).toBe("연결 끊김 · 마지막 확인 20분 전");
    });

    test("a page shown again after a sleep reads at once", async () => {
      const view = await openApp(device(NODE), { source: coreLike().source });
      await waitFor(() => expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 방금"));
      await pass(1000);
      await show("hidden");
      vi.setSystemTime(Date.now() + 3 * 3_600_000);
      await show("visible");
      await pass(1000);
      expect(view.getByTestId("node-status").textContent).toBe("연결 끊김 · 마지막 확인 3시간 전");
    });

    test("it reads once a minute, and not while hidden, while a read hangs or after it is left", async () => {
      const core = coreLike(), view = await openApp(device(NODE), { source: core.source });
      await waitFor(() => expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 방금"));
      await pass(1000);
      const readsIn = async (minutes: number) => { const before = core.reads; await pass(minutes * 60_000); return core.reads - before; };
      expect(await readsIn(5)).toBe(5);
      await show("hidden");
      expect(await readsIn(5)).toBe(0);
      await show("visible");
      await go("#/settings/history");
      expect(await readsIn(5)).toBe(0);
      const before = core.reads;
      let release = () => {};
      core.held = new Promise((resolve) => { release = resolve; });
      await go(device(NODE));
      expect(core.reads).toBe(before + 1);
      expect(await readsIn(5)).toBe(0);
      release();
      await pass(1000);
      expect(core.reads).toBe(before + 1);
    });
  });

  test("a node being emptied says so, and a node that is gone waits for nothing", async () => {
    const short = { ...live(2 * 1024), build_runs: 3 };
    const emptied = await openWith("모래톱", (node) => { node.live = { ...short, pressure: "drain" }; });
    expect([rowsOf(emptied, "node-facts")["여유 공간"], emptied.getByTestId("device-room").querySelector(".settings-pill")?.textContent]).toEqual(["2 GB | 배정 중단", "배정 중단"]);
    await act(async () => cleanup());
    const gone = await openWith("물레방아", (node) => { node.lastReport!.live = short; });
    expect(rowsOf(gone, "node-facts")["여유 공간"]).toBe("2 GB | 디스크 공간 확인 필요");
  });

  // Under 16 GiB the core gives a node no work, and a failed measurement arrives as zero.
  test.each([[0, "디스크 공간 확인 필요"], [5 * 1024, "5 GB | 디스크 공간 확인 필요"], [16 * 1024 - 1, "15.9 GB | 디스크 공간 확인 필요"], [16 * 1024, "16 GB | 사용 가능"]])("%i MiB of free space reads %s, and the node's own state agrees", async (disk, words) => {
    const view = await openWith("모래톱", (node) => { node.live = live(disk); });
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe(words);
    expect(view.getByTestId("device-room").querySelector(".settings-pill")?.textContent).toBe(words.split(" | ").at(-1));
  });

  test("a node that never reported has nothing checked", async () => {
    const view = await openWith("모래톱", (node) => { delete node.live; delete node.lastReport; Object.assign(node, { joined: false, reported: false, seenAt: null, os: null, arch: null, allocation: null, tools: [] }); });
    expect(view.getByTestId("node-status").textContent).toBe(W.nodeWaiting);
    expect([...new Set(Object.values(rowsOf(view, "node-permissions")))]).toEqual(["확인 안 됨"]);
    expect(rowsOf(view, "node-facts")).toEqual({ 운영체제: "확인 안 됨", 아키텍처: "확인 안 됨", "할당 방식": "확인 안 됨", "작업 조건": "확인 안 됨", "여유 공간": "측정 안 됨" });
  });

  test("a disconnected node keeps its last values with their time and calls none of them usable now", async () => {
    const view = await openWith("물레방아");
    expect(view.getByTestId("node-status").textContent).toBe("연결 끊김 · 글결 시간 초과 · 마지막 확인 3시간 전");
    expect(view.getByTestId("device-room").textContent).toContain("메모리 4 GB · 프로세서 2개 · GPU 0개");
    expect(view.getByTestId("node-facts").querySelector(".settings-head")?.textContent).toBe("측정값마지막 값 3시간 전");
    expect(rowsOf(view, "node-facts")).toMatchObject({ 운영체제: "리눅스", "여유 공간": "40 GB" });
    expect(view.getByTestId("node-permissions").querySelector(".settings-head")?.textContent).toBe("앱 권한마지막 값 3시간 전");
    expect(rowsOf(view, "node-permissions")["도구 접근"]).toBe("글결 시간 초과 · 탐색 정상");
    expect(Array.from(view.getByTestId("device-page").querySelectorAll(".settings-head"), (head) => head.textContent)).toContain(`${W.tools}마지막 값 3시간 전`);
    expect(view.getByTestId("device-page").textContent).not.toContain("사용 가능");
  });

  const heads = (view: View) => ["node-facts", "node-permissions"].map((group) => view.getByTestId(group).querySelector(".settings-head")?.textContent);

  test("after a core restart a node shows its last report with that report's own time, never as now", async () => {
    const view = await openWith("모래톱", (node) => { delete node.live; Object.assign(node, { seenAt: null, lastReport: { at: Math.floor(Date.now() / 1000) - 4 * 60, live: live(40 * 1024) } }); });
    expect(view.getByTestId("node-status").textContent).toBe("연결 끊김 · 마지막 확인 4분 전");
    expect(view.getByTestId("device-room").textContent).toContain("메모리 4 GB · 프로세서 2개 · GPU 0개");
    expect(heads(view)).toEqual(["측정값마지막 값 4분 전", "앱 권한마지막 값 4분 전"]);
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("40 GB");
    expect(view.getByTestId("device-page").textContent).not.toMatch(/사용 가능|방금/);
  });

  test("after a core restart a node whose stored contact still counts shows its stored values with their time", async () => {
    const view = await openWith("모래톱", (node) => { const at = Math.floor(Date.now() / 1000); delete node.live; Object.assign(node, { seenAt: at - 9 * 60, lastReport: { at: at - 4 * 60, live: live(40 * 1024) } }); });
    expect(view.getByTestId("node-status").textContent).toBe("연결됨 · 마지막 확인 4분 전");
    expect(heads(view)).toEqual(["측정값마지막 값 4분 전", "앱 권한마지막 값 4분 전"]);
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("40 GB");
    expect(view.getByTestId("device-page").textContent).not.toContain("사용 가능");
  });

  test.each([["behind", 3 * 3600], ["ahead of", -3 * 3600]])("on a device whose clock is %s the core's, a silent node's times are the core's", async (_, ahead) => {
    vi.useFakeTimers(FAKE_TIMERS);
    onTestFinished(() => { vi.useRealTimers(); });
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source);
    let failing = false;
    source.read = (async (name: "devices", id?: string) => {
      if (name === "devices" && failing) return { kind: "failed", offline: false, at: Math.floor(Date.now() / 1000) };
      const result = await read(name, id);
      if (name !== "devices" || result.kind !== "data") return result;
      const times = ["at", "since", "seenAt"], data = JSON.parse(JSON.stringify(result.data), (key, value) => times.includes(key) && typeof value === "number" ? value + ahead : value);
      return { ...result, data };
    }) as typeof source.read;
    const { view } = await openNode("물레방아", source);
    const said = () => [view.getByTestId("node-status").textContent, view.getByTestId("device-offline").textContent, ...heads(view), view.getAllByTestId("machine-tool")[0].closest(".settings-group")?.querySelector(".settings-head")?.textContent, view.getAllByTestId("machine-tool")[0].querySelector(".sub")?.textContent];
    const expected = (silent: number) => [`연결 끊김 · 글결 시간 초과 · 마지막 확인 ${silent}시간 전`, expect.stringContaining(`마지막 확인 ${silent}시간 전`), `측정값마지막 값 ${silent}시간 전`, `앱 권한마지막 값 ${silent}시간 전`, `도구마지막 값 ${silent}시간 전`, `시간 초과 · ${silent + 1}시간 전 · 로그인 여부 미확인`];
    expect(said()).toEqual(expected(3));
    // Without a new answer the times go on from the last one.
    failing = true;
    await act(async () => { await vi.advanceTimersByTimeAsync(3_600_000); });
    expect(said()).toEqual(expected(4));
  });

  test("a node that went silent reads its last report, not the present one", async () => {
    const view = await openWith("물레방아", (node) => { node.live = { ...live(99 * 1024), avail_memory_mib: 99 * 1024 }; });
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("40 GB");
    expect(view.getByTestId("device-room").textContent).toContain("메모리 4 GB");
  });

  test("a last report without capacity gives its time and calls the values not measured", async () => {
    const view = await openWith("물레방아", (node) => { delete node.live; delete node.lastReport!.live; });
    expect(heads(view)).toEqual(["측정값마지막 값 3시간 전", "앱 권한마지막 값 3시간 전"]);
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("측정 안 됨");
    expect(view.getByTestId("device-room").textContent).toContain("남은 자원 측정 안 됨");
  });

  test("a node without a last report says that there is none", async () => {
    const view = await openWith("물레방아", (node) => { delete node.live; delete node.lastReport; });
    expect(heads(view)).toEqual(["측정값보고 없음", "앱 권한보고 없음"]);
    expect(rowsOf(view, "node-facts")["여유 공간"]).toBe("측정 안 됨");
    expect(view.getByTestId("device-page").textContent).not.toContain("마지막 값");
  });

  test.each([true, false])("Back from a node returns to the node list (wide: %s)", async (wide) => {
    const view = await openApp("#/nodes", { wide });
    fireEvent.click((await view.findAllByTestId("node-row"))[2].querySelector("a")!);
    await view.findByTestId("node-status");
    fireEvent.click(view.getByTestId("back"));
    await waitFor(() => expect(window.location.hash).toBe("#/nodes"));
    expect(await view.findByTestId("screen-nodes")).toBeTruthy();
  });
});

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
