import { render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";

// An agent row is the name, a mark while one of its goals runs, a dot when that agent waits, and one line. A row with no last line draws no preview.

function open(wide: boolean, source: SyntheticSource) {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: wide, media: query, addEventListener() {}, removeEventListener() {} }));
  // A phone shows the rows on the list, its first screen; a wide window beside the chat.
  window.history.replaceState(null, "", wide ? "/app/#/talk/ag-3" : "/app/#/talk");
  return render(<App store={new Store(source)} />);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

/** One agent keeps no open to-do, so that row draws no wait mark. */
function hubShaped(): SyntheticSource {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const rows = source.scene.rows;
  const stopped = rows.find((row) => row.kind === "task" && row.state === "stopped")!;
  for (let index = 0; index < 4; index += 1) rows.push({ ...stopped, id: `k-2${index}` });
  const quenna = source.scene.agents.agents.find((agent) => agent.name === "Quenna")!;
  const kept = rows.filter((row) => !(row.kind === "todo" && row.agent === quenna.id));
  rows.splice(0, rows.length, ...kept);
  return source;
}

/** Text nodes that are a number alone: a count with no word reads as unread mail. */
function bareNumbers(root: Element): string[] {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const found: string[] = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) if (/^\s*\d+\s*$/.test(node.textContent ?? "")) found.push(node.textContent!);
  return found;
}

test.each([true, false])("an agent row is its name, a dot when it waits, and one line (wide %s)", async (wide) => {
  const view = open(wide, hubShaped());
  const row = (index: number) => view.getByTestId(`nav-talk-${index}`);
  await waitFor(() => expect(row(0).querySelector("[data-testid=talk-preview]")?.textContent).toBe("변경 목록을 모으는 중이에요. 배포 순서는 답을 기다려요."));
  expect(row(1).querySelector("[data-testid=talk-preview]")).toBeNull();
  expect(row(2).querySelector("[data-testid=talk-preview]")).toBeNull();
  const line = row(1).querySelector("[data-testid=talk-name-line]");
  // Mirel keeps goals that run: the row says so with a mark, and Quenna's goal waits, so its row has none (lina-app#514).
  expect(line?.querySelector("[data-testid=talk-running]")?.getAttribute("aria-label")).toBe("진행 중");
  expect(line?.querySelector("[data-testid=talk-stopped]")).toBeNull();
  expect(row(2).querySelector("[data-testid=talk-running]")).toBeNull();
  expect(line?.querySelector("[data-testid=talk-wait]")?.getAttribute("aria-hidden")).toBe("true");
  expect(line?.querySelector(".one-line")?.textContent).toBe("Mirel");
  expect(bareNumbers(row(1))).toEqual([]);
  expect(row(1).querySelector("a")?.getAttribute("aria-label")).toBe("Mirel");
  expect(row(2).querySelector("[data-testid=talk-wait]")).toBeNull();
  expect(row(2).querySelector("a")?.getAttribute("aria-label")).toBe("Quenna");
  expect(row(2).textContent).not.toMatch(/진행 중|중단됨/);
  view.unmount();
});

test.each([true, false])("a pending approval and no open to-do draws the wait dot (wide %s)", async (wide) => {
  const source = hubShaped();
  const quenna = source.scene.agents.agents.find((agent) => agent.name === "Quenna")!;
  const read = source.read.bind(source);
  const approval = { agent: quenna.id, request_id: "ap-q", target: "rm -r build", action_summary: "recursive delete", content_version: "v1", expires_at: 4_000_000_000, state: "pending" as const };
  vi.spyOn(source, "read").mockImplementation((async (name: string, id?: string) => (name === "approvals" ? { kind: "data", data: { approvals: [approval], biometric: false }, at: 1 } : read(name as "items", id))) as typeof source.read);
  const view = open(wide, source);
  await waitFor(() => {
    const row = view.getByTestId("nav-talk-2");
    expect(row.querySelector("[data-testid=talk-name-line] .one-line")?.textContent).toBe("Quenna");
    expect(row.querySelector("[data-testid=talk-wait]")).toBeTruthy();
  });
  view.unmount();
});
