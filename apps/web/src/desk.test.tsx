import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/preact";
import JSZip from "jszip";
import { afterEach, expect, test, vi } from "vitest";
import type { DeskTree } from "../../client/src/api/client";
import { HttpSource } from "../../client/src/data/http-source";
import type { DeskNode } from "../../client/src/model/desk";
import { Nodes } from "./screens/desk";
import { OfficePreview } from "./screens/desk-office";
import { openApp } from "./test/helpers";
import { SyntheticSource } from "./data/synthetic-source";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test("a press on a row further down keeps the list where it was scrolled", async () => {
  const app = await openApp("#/desk"), row = await app.findByRole("link", { name: "quote.pdf" });
  const pane = row.closest<HTMLElement>(".list-pane")!;
  pane.scrollTop = 200;
  fireEvent.pointerDown(row);
  fireEvent.focusIn(row);
  expect(pane.scrollTop).toBe(200);
});

test("a press keeps the list still after closing a file whose row a folded folder hides", async () => {
  const app = await openApp("#/desk/studio/notes/mix/take-1.txt");
  fireEvent.click(await app.findByRole("button", { name: "studio" }));
  fireEvent.click(await app.findByTestId("frame-close"));
  await app.findByRole("region", { name: "최근 파일" });
  const row = app.getByRole("link", { name: "quote.pdf" }), pane = row.closest<HTMLElement>(".list-pane")!;
  pane.scrollTop = 200;
  fireEvent.pointerDown(row);
  fireEvent.focusIn(row);
  expect(pane.scrollTop).toBe(200);
});

test("recent files open the same tree entry without preloading other files", async () => {
  const source = new SyntheticSource();
  const read = vi.spyOn(source, "deskFile");
  const app = await openApp("#/desk", { source });
  const recent = await app.findByRole("region", { name: "최근 파일" });
  const first = within(recent).getAllByRole("button")[0];
  expect(first.textContent).toContain("take-1.txt");
  expect(first.textContent).toContain("1.2KB");
  expect(read).not.toHaveBeenCalled();
  fireEvent.click(first);
  const file = await app.findByRole("link", { name: "take-1.txt" });
  expect(file.getAttribute("aria-current")).toBe("page");
  await waitFor(() => expect(read).toHaveBeenCalledWith("studio", "notes/mix/take-1.txt", undefined));
});

test("Desk filters on a phone keep only the folders leading to matching files", async () => {
  const app = await openApp("#/desk", { wide: false });
  const desk = within(await app.findByTestId("screen-desk"));
  const folder = (name: string) => desk.getByRole("button", { name });
  fireEvent.click(folder("필터"));
  const type = desk.getByRole("combobox", { name: "종류" });
  const author = desk.getByRole("combobox", { name: "수정자" });
  fireEvent.change(type, { target: { value: "TXT" } });
  fireEvent.click(folder("studio"));
  expect(desk.queryByRole("button", { name: "notes" })).toBeTruthy();
  fireEvent.click(folder("notes"));
  fireEvent.click(folder("mix"));
  expect(desk.getByRole("link", { name: "take-1.txt" })).toBeTruthy();
  expect(desk.queryByRole("button", { name: "media" })).toBeNull();
  fireEvent.change(author, { target: { value: "Owner" } });
  expect(desk.queryByRole("button", { name: "notes" })).toBeNull();
  fireEvent.change(type, { target: { value: "" } });
  expect(desk.getByRole("link", { name: "plan.md" })).toBeTruthy();
  expect(desk.queryByRole("button", { name: "mix" })).toBeNull();
});

test("a filter in a window lists the matching files under the folder each stands in, and clearing it brings the folders back", async () => {
  const app = await openApp("#/desk");
  const desk = within(await app.findByTestId("screen-desk"));
  fireEvent.click(desk.getByRole("button", { name: "필터" }));
  const choose = (label: string, option: string) => {
    fireEvent.click(desk.getByRole("combobox", { name: label }));
    fireEvent.click(desk.getByRole("option", { name: option }));
  };
  choose("종류", "TXT");
  expect(within(desk.getByRole("heading", { name: "studio/notes/mix · TXT 1개" }).closest("section")!).getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual(["#/desk/studio/notes/mix/take-1.txt"]);
  expect(desk.queryByRole("button", { name: "studio" })).toBeNull();
  choose("수정자", "Owner");
  expect(desk.getByText("결과 없음")).toBeTruthy();
  fireEvent.click(desk.getByRole("button", { name: "필터 지우기" }));
  expect(desk.getByRole("button", { name: "studio" })).toBeTruthy();
});

test("a filter tells two goals of one title apart by the folder each has on disk", async () => {
  const source = new SyntheticSource(), read = source.read.bind(source);
  source.read = async (name, id) => {
    const result = await read(name, id);
    if (result.kind !== "data" || !("areas" in result.data)) return result;
    const folder = (path: string, title: string) => ({ kind: "folder" as const, path, changed_at: 1, goal: { id: path, title, started_at: 1, state: "open" as const } });
    const file = (path: string) => ({ kind: "file" as const, path, size: 1, changed_at: 1 });
    return { ...result, data: { ...result.data, areas: [], inbox: { ...result.data.inbox, entries: [folder("G1", "보고서"), file("G1/one.pdf"), folder("G2", "보고서"), file("G2/two.pdf"), folder("G3", "계약"), file("G3/three.pdf")] } } };
  };
  const app = await openApp("#/desk", { source }), desk = within(await app.findByTestId("screen-desk"));
  fireEvent.click(desk.getByRole("button", { name: "필터" }));
  fireEvent.click(desk.getByRole("combobox", { name: "종류" }));
  fireEvent.click(desk.getByRole("option", { name: "PDF" }));
  const filesUnder = (name: string) => within(desk.getByRole("heading", { name }).closest("section")!).getAllByRole("link").map((link) => link.getAttribute("aria-label"));
  expect(filesUnder("인박스/보고서 · G1 · PDF 1개")).toEqual(["one.pdf"]);
  expect(filesUnder("인박스/보고서 · G2 · PDF 1개")).toEqual(["two.pdf"]);
  expect(filesUnder("인박스/계약 · PDF 1개")).toEqual(["three.pdf"]);
});

test("a window's filter menu is worked by keys alone, and Escape closes the menu but not the open file", async () => {
  const app = await openApp("#/desk/studio/notes/mix/take-1.txt");
  fireEvent.click(await app.findByRole("button", { name: "필터" }));
  const type = app.getByRole("combobox", { name: "종류" });
  type.focus();
  const press = (key: string) => fireEvent.keyDown(type, { key });
  const active = () => document.getElementById(type.getAttribute("aria-activedescendant") ?? "")?.textContent;
  press("ArrowDown");
  expect([type.getAttribute("aria-expanded"), active()]).toEqual(["true", "전체"]);
  press("End");
  const last = active();
  press("ArrowDown");
  expect(active()).toBe(last);
  press("t");
  expect(active()).toBe("TXT");
  press("Escape");
  expect(app.queryByRole("listbox")).toBeNull();
  expect(type.textContent).toBe("전체");
  expect(app.getByTestId("screen-file")).toBeTruthy();
  press("p");
  press("Enter");
  expect(type.textContent).toBe("PDF");
  expect(document.activeElement).toBe(type);
  press("Enter");
  expect(app.getByRole("option", { name: "PDF" }).getAttribute("aria-selected")).toBe("true");
  press("Home");
  press("Tab");
  expect(type.textContent).toBe("전체");
});

test("an open folder shows the way to it, and a step of that way leads back", async () => {
  const app = await openApp("#/desk");
  const desk = within(await app.findByTestId("screen-desk"));
  for (const name of ["studio", "notes", "mix"]) fireEvent.click(desk.getByRole("button", { name }));
  const trail = within(desk.getByRole("navigation", { name: "파일" }));
  expect(trail.getByText("mix").getAttribute("aria-current")).toBe("location");
  fireEvent.click(trail.getByRole("button", { name: "notes" }));
  expect(trail.getByText("notes").getAttribute("aria-current")).toBe("location");
  expect(trail.queryByText("mix")).toBeNull();
  fireEvent.click(trail.getByRole("button", { name: "데스크" }));
  expect(desk.queryByRole("navigation", { name: "파일" })).toBeNull();
  expect(desk.getByRole("region", { name: "최근 파일" })).toBeTruthy();
});

test.each([[412, "같은 이름의 파일 있음"], [403, "이 기기에 변경 권한 없음"], [500, "저장하지 못함 · 다시 시도"], [200, null]])("an upload only ever makes a new inbox file (%i)", async (status, message) => {
  const source = new SyntheticSource({ deskVersions: true });
  const save = vi.spyOn(source.deskVersions!, "save").mockResolvedValue(status === 200 ? { ok: true, data: { commit: "new" } } : { ok: false, status } as never);
  const app = await openApp("#/desk", { source });
  const file = new File(["text"], "보고서.txt".normalize("NFD")), field = await app.findByLabelText("파일 올리기");
  const refresh = vi.spyOn(app.store, "invalidate");
  fireEvent.change(field, { target: { files: [file] } });
  await waitFor(() => expect(save).toHaveBeenCalledExactlyOnceWith({ repo: "inbox", path: "보고서.txt".normalize("NFC") }, file, { kind: "create" }));
  if (status === 200) {
    await waitFor(() => expect(refresh).toHaveBeenCalledExactlyOnceWith([["desk"]]));
    expect(app.queryByRole("alert")).toBeNull();
  } else {
    const alert = await app.findByRole("alert");
    expect(alert.textContent).toBe(message);
    expect(refresh).not.toHaveBeenCalled();
  }
});

test("sorting file sizes keeps each link in its open folder", async () => {
  const source = new SyntheticSource();
  const read = source.read.bind(source);
  source.read = async (name, id) => {
    const result = await read(name, id);
    if (result.kind !== "data" || !("areas" in result.data)) return result;
    const inbox = result.data.inbox;
    return { ...result, data: { ...result.data, inbox: { ...inbox, entries: [...inbox.entries,
      { kind: "file" as const, path: "G1/small.txt", size: 42, changed_at: 1_796_100_000 }] } } };
  };
  const app = await openApp("#/desk", { source });
  const desk = within(await app.findByTestId("screen-desk"));
  fireEvent.click(desk.getAllByRole("button").find((row) => row.classList.contains("desk-row"))!);
  const ordered = () => desk.getAllByRole("link").map((link) => link.getAttribute("href")).filter((url) => url?.startsWith("#/desk/inbox/G1/"));
  const paths = ["#/desk/inbox/G1/changes.md", "#/desk/inbox/G1/small.txt"];
  await waitFor(() => expect(ordered()).toEqual(paths));
  const size = desk.getByRole("button", { name: "크기" });
  fireEvent.click(size);
  expect(ordered()).toEqual([...paths].reverse());
  fireEvent.click(size);
  expect(ordered()).toEqual(paths);
  fireEvent.click(size);
  fireEvent.click(desk.getByRole("link", { name: "changes.md" }));
  await waitFor(() => expect(desk.getByRole("link", { name: "changes.md" }).getAttribute("aria-current")).toBe("page"));
  expect(ordered()).toEqual([...paths].reverse());
});

test("CSV preview preserves leading zeroes and quoted commas as cell text", async () => {
  const source = new SyntheticSource();
  const blob = new Blob(['code,name\n001,"one,two"']);
  source.deskFile = async () => ({ ok: true, kind: "bytes", size: blob.size, blob });
  const app = await openApp("#/desk/inbox/data.csv", { source });
  const grid = within(await app.findByRole("table"));
  expect(app.getByRole("link", { name: "파일 받기" }).getAttribute("download")).toBe("data.csv");
  expect(grid.getAllByRole("cell").map((cell) => cell.textContent)).toEqual(["code", "name", "001", "one,two"]);
});

test("desk folder tree shows empty label for empty folders and never renders empty lists", async () => {
  const nodes: DeskNode[] = [{ name: "목표", path: "g", kind: "folder", children: [] }];
  const empty = render(<ul><Nodes repo="inbox" nodes={nodes} depth={0} open={new Set(["inbox/g"])} toggle={() => {}} /></ul>);
  expect(empty.container.querySelector("li ul li .empty")).not.toBeNull();
  empty.unmount();

  for (const [repos, opened] of [[[{ repo: "home", entries: [] }], "home"], [[{ repo: "studio", entries: [] }, { repo: "mix", entries: [] }], "mix"]] as const) {
    const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
    const tree: DeskTree = { areas: [{ area: repos.length === 1 ? opened : "studio", repos: repos.map((r) => ({ ...r, entries: [...r.entries] })) }], inbox: { repo: "inbox", entries: [] } };
    const read = source.read.bind(source);
    source.read = (async (name: string, id?: string) => (name === "desk" ? { kind: "data", data: tree, at: Date.now() / 1000 } : read(name as never, id))) as typeof source.read;
    const view = await openApp("#/desk", { source });
    const scr = await waitFor(() => view.getByTestId("screen-desk"));
    fireEvent.click(await waitFor(() => view.getByRole("button", { name: tree.areas[0].area })));
    if (repos.length > 1) fireEvent.click(await waitFor(() => view.getByRole("button", { name: opened })));
    expect(scr.querySelectorAll(".desk-tree li ul li .empty")).toHaveLength(1);
    expect(scr.querySelector("ul:empty")).toBeNull();
    view.unmount();
  }
});

test("the list tells loading, a failed read, no connection and an empty Desk apart, and retry reads it again", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) }), read = source.read.bind(source);
  const empty: DeskTree = { areas: [], inbox: { repo: "inbox", entries: [] } };
  let answer: Promise<unknown> = new Promise(() => {});
  source.read = (async (name: string, id?: string) => name === "desk" ? answer : read(name as never, id)) as typeof source.read;
  const loading = await openApp("#/desk", { source });
  expect(within(loading.container.querySelector<HTMLElement>(".list-pane")!).getByRole("status").textContent).toBe("불러오는 중");
  loading.unmount();

  answer = Promise.resolve({ kind: "failed", denied: false, offline: false, at: 1 });
  const app = await openApp("#/desk", { source });
  const pane = within(app.container.querySelector<HTMLElement>(".list-pane")!);
  await pane.findByText(/읽기 실패/);
  app.store.offlineSince = 1;
  app.store.notify();
  await pane.findByText(/연결 끊김/);
  app.store.offlineSince = null;
  answer = Promise.resolve({ kind: "data", data: empty, at: Date.now() / 1000 });
  fireEvent.click(pane.getByRole("button", { name: "다시 시도" }));
  const desk = within(await app.findByTestId("screen-desk"));
  expect(desk.queryByRole("region", { name: "최근 파일" })).toBeNull();
  expect(desk.getByRole("heading", { name: "인박스" }).closest("section")!.querySelector(".empty")).not.toBeNull();
});

test("the file view distinguishes an unsupported format from a large file without a read address", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const large = await openApp("#/desk/studio/media/session.wav", { source });
  await large.findByText("파일 주소 없음");
  expect(large.queryByRole("button", { name: "다시 시도" })).not.toBeNull();
  large.unmount();

  source.deskFile = async () => ({ ok: true, kind: "bytes", size: 2, blob: new Blob(["AB"]) });
  const unknown = await openApp("#/desk/inbox/archive.bin", { source });
  await unknown.findByText("미리보기를 지원하지 않는 형식");
  expect(unknown.queryByRole("button", { name: "다시 시도" })).toBeNull();
});

test.each([404, 410, 403, 503, 0])("the file view tells missing content, no connection and other read errors apart, and only a refusal offers no retry (%i)", async (status) => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  source.runFile = async () => ({ ok: false, status });
  const view = await openApp("#/runs/demo/missing.pdf", { source });
  const line = await view.findByText(status === 404 || status === 410 ? /찾을 수 없음/ : status === 0 ? /연결 끊김/ : /읽기 실패/);
  expect(within(line).queryAllByRole("button", { name: "다시 시도" })).toHaveLength(status === 403 ? 0 : 1);
});

test("an external Desk download saves the fetched bytes under the original name", async () => {
  const source = new SyntheticSource();
  const url = "https://storage.example.com/objects/abc123?signature=test";
  source.deskFile = async () => ({ ok: true, kind: "large", size: 4, url });
  // A file of several gigabytes fits in a blob, which the browser keeps out of memory, but not in one buffer.
  const answer = Object.assign(new Response("data"), { arrayBuffer: () => Promise.reject(new TypeError("Failed to fetch")) });
  const fetchFile = vi.fn(async () => answer);
  vi.stubGlobal("fetch", fetchFile);
  const created = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:desk-download");
  const saved: string[][] = [];
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
    saved.push([this.href, this.download]);
  });
  try {
    const app = await openApp("#/desk/inbox/exports/summary.bin", { source });
    const action = await app.findByText("파일 받기");
    expect(fetchFile).not.toHaveBeenCalled();
    fireEvent.click(action);
    await waitFor(() => expect(saved).toEqual([["blob:desk-download", "summary.bin"]]));
    expect(fetchFile).toHaveBeenCalledExactlyOnceWith(url, expect.objectContaining({ credentials: "omit" }));
    const [blob] = created.mock.calls[0];
    expect("text" in blob && await blob.text()).toBe("data");
  } finally {
    click.mockRestore();
    created.mockRestore();
  }
});

test("an expired download gets a new address only when the reader retries", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const read = vi.spyOn(source, "deskFile").mockResolvedValueOnce({ ok: true, kind: "large", size: 42, url: "/first" })
    .mockResolvedValue({ ok: true, kind: "large", size: 42, url: "/second" });
  const download = vi.fn(async (url: string) => url === "/second" ? new Response("Fresh text")
    : Response.json({ error: { code: "address_expired" } }, { status: 403 }));
  vi.stubGlobal("fetch", download);
  const view = await openApp("#/desk/inbox/draft.md", { source });
  await view.findByText("파일 주소 만료");
  expect(read).toHaveBeenCalledTimes(1);
  expect(download).toHaveBeenCalledExactlyOnceWith("/first", { credentials: "omit" });
  fireEvent.click(view.getByRole("button", { name: "다시 시도" }));
  await view.findByText("Fresh text");
  expect(read).toHaveBeenCalledTimes(2);
  expect(download).toHaveBeenLastCalledWith("/second", { credentials: "omit" });
});

test.each([
  [JSON.stringify({ error: { code: "address_refused" } }), "파일 접근 거절"],
  [JSON.stringify({ error: { code: "other", message: "address_expired" } }), "읽기 실패"],
  ["", "읽기 실패"],
  ["<html>address_expired</html>", "읽기 실패"],
])("a forbidden download does not request another address for %s", async (body, message) => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const read = vi.spyOn(source, "runFile").mockResolvedValue({ ok: true, kind: "large", size: 42, url: "/first" });
  const download = vi.fn(async () => new Response(body, { status: 403 }));
  vi.stubGlobal("fetch", download);
  const view = await openApp("#/runs/demo/result.md", { source });
  await view.findByText(message);
  expect(view.queryByRole("button", { name: "다시 시도" })).toBeNull();
  expect(view.queryByTestId("token-entry")).toBeNull();
  expect(read).toHaveBeenCalledTimes(1);
  expect(download).toHaveBeenCalledTimes(1);
});

test.each([404, 410, 503])("retry gets a fresh address after a temporary text link returns %i", async (status) => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  source.runFile = vi.fn().mockResolvedValueOnce({ ok: true, kind: "large", size: 42, url: "/first" })
    .mockResolvedValue({ ok: true, kind: "large", size: 42, url: "/second" });
  vi.stubGlobal("fetch", async (url: string) => url === "/second" ? new Response("Fresh text") : new Response("", { status }));
  const view = await openApp("#/runs/demo/result.md", { source });
  await view.findByText(status === 404 || status === 410 ? "찾을 수 없음" : "읽기 실패");
  fireEvent.click(await view.findByRole("button", { name: "다시 시도" }));
  await view.findByText("Fresh text");
});

test("an unavailable Office download can be retried without app credentials", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  source.deskFile = async () => ({ ok: true, kind: "large", size: 42, url: "/download" });
  const download = vi.fn(async () => new Response("", { status: 410 }));
  vi.stubGlobal("fetch", download);
  const view = await openApp("#/desk/inbox/sheet.xlsx", { source });
  await view.findByText("찾을 수 없음");
  expect(download).toHaveBeenCalledExactlyOnceWith("/download", { credentials: "omit" });
  fireEvent.click(await view.findByRole("button", { name: "다시 시도" }));
  await waitFor(() => expect(download).toHaveBeenCalledTimes(2));
});

test("a temporary address is expired only when the response date confirms it", async () => {
  const expires = 1_750_000_000;
  for (const offset of [-1, 0, 1, null]) {
    const headers = new Headers({ "Content-Type": "application/vnd.lina.large-file+json" });
    if (offset !== null) headers.set("Date", new Date((expires + offset) * 1000).toUTCString());
    const source = new HttpSource("web", { token: () => null, fetch: async () => Response.json({ size: 42, url: "/demo", expires_at: expires }, { headers }) });
    const result = await source.runFile("demo", "sample.pdf");
    if (offset === null || offset < 0) expect(result).toMatchObject({ ok: true, url: "/demo" });
    else expect(result).toEqual({ ok: false, status: 410 });
  }
});

test("retry reads the same file again and shows the new contents", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  vi.spyOn(source, "deskFile").mockResolvedValueOnce({ ok: false, status: 503 });
  const view = await openApp("#/desk/studio/notes/mix/take-1.txt", { source });
  await view.findByText("읽기 실패");
  fireEvent.click(await view.findByRole("button", { name: "다시 시도" }));
  await view.findByText(/vocal -3 dB/);
  expect(view.queryByText("읽기 실패")).toBeNull();
});

test("OfficePreview strips docx altChunk/javascript links and escapes HTML in xlsx cells", async () => {
  const W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
  const R_NS = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
  const S_NS = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
  const RELS = "http://schemas.openxmlformats.org/package/2006/relationships";
  const types = (parts: Record<string, string>) => `<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="html" ContentType="text/html"/>${Object.entries(parts).map(([p, t]) => `<Override PartName="/${p}" ContentType="application/vnd.openxmlformats-officedocument.${t}+xml"/>`).join("")}</Types>`;
  const rels = (...links: string[]) => `<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="${RELS}">${links.join("")}</Relationships>`;

  const dZip = new JSZip();
  dZip.file("[Content_Types].xml", types({ "word/document.xml": "wordprocessingml.document.main" }));
  dZip.file("_rels/.rels", rels(`<Relationship Id="rId1" Type="${R_NS}/officeDocument" Target="word/document.xml"/>`));
  dZip.file("word/_rels/document.xml.rels", rels(`<Relationship Id="chunk1" Type="${R_NS}/aFChunk" Target="chunk.html"/>`, `<Relationship Id="link1" Type="${R_NS}/hyperlink" Target="javascript:parent.pwned=1" TargetMode="External"/>`));
  dZip.file("word/chunk.html", "<html><body><script>parent.pwned = true</script>chunk</body></html>");
  dZip.file("word/document.xml", `<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="${W_NS}" xmlns:r="${R_NS}"><w:body><w:p><w:r><w:t>본문</w:t></w:r></w:p><w:altChunk r:id="chunk1"/><w:p><w:hyperlink r:id="link1"><w:r><w:t>링크</w:t></w:r></w:hyperlink></w:p></w:body></w:document>`);
  const docx = await dZip.generateAsync({ type: "blob" });

  const { container: dCont } = render(<OfficePreview kind="document" content={docx} />);
  let root: ShadowRoot | null = null;
  await waitFor(() => { root = dCont.querySelector(".desk-office > div")?.shadowRoot ?? null; expect(root?.textContent).toContain("링크"); });
  expect(root!.textContent).toContain("본문");
  expect(root!.querySelector("iframe")).toBeNull();
  expect(root!.textContent).not.toContain("chunk");
  const link = [...root!.querySelectorAll("a")].find((a) => a.textContent === "링크");
  expect(link).toBeDefined();
  expect(link!.hasAttribute("href")).toBe(false);

  const xZip = new JSZip();
  xZip.file("[Content_Types].xml", types({ "xl/workbook.xml": "spreadsheetml.sheet.main", "xl/worksheets/sheet1.xml": "spreadsheetml.worksheet", "xl/sharedStrings.xml": "spreadsheetml.sharedStrings" }));
  xZip.file("_rels/.rels", rels(`<Relationship Id="rId1" Type="${R_NS}/officeDocument" Target="xl/workbook.xml"/>`));
  xZip.file("xl/_rels/workbook.xml.rels", rels(`<Relationship Id="rId1" Type="${R_NS}/worksheet" Target="worksheets/sheet1.xml"/>`, `<Relationship Id="rId2" Type="${R_NS}/sharedStrings" Target="sharedStrings.xml"/>`));
  xZip.file("xl/workbook.xml", `<workbook xmlns="${S_NS}" xmlns:r="${R_NS}"><sheets><sheet name="예산" sheetId="1" r:id="rId1"/></sheets></workbook>`);
  xZip.file("xl/sharedStrings.xml", `<sst xmlns="${S_NS}" count="1" uniqueCount="1"><si><r><t>&lt;img src=x onerror="parent.pwned=1"&gt;</t></r></si></sst>`);
  xZip.file("xl/worksheets/sheet1.xml", `<worksheet xmlns="${S_NS}"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c></row></sheetData></worksheet>`);
  const { container: xCont } = render(<OfficePreview kind="sheet" content={await xZip.generateAsync({ type: "blob" })} />);
  await waitFor(() => expect(xCont.querySelector("td")).not.toBeNull());
  expect(xCont.querySelector("td")!.textContent).toBe('<img src=x onerror="parent.pwned=1">');
  expect(xCont.querySelector("img")).toBeNull();
});

test("a file whose address cannot be fetched says so as a lost connection only while the device is offline", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  source.deskFile = async () => ({ ok: true, kind: "large", size: 4, url: "/large" });
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("network")));
  const online = vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
  const offline = await openApp("#/desk/inbox/notes.txt", { source });
  await offline.findByText(/연결 끊김/);
  offline.unmount();
  online.mockReturnValue(true);
  const refused = await openApp("#/desk/inbox/notes.txt", { source });
  await refused.findByText(/읽기 실패/);
  online.mockRestore();
});

test.each([["notes.txt", "a large text"], ["pic.png", "a picture"], ["take.mp3", "a sound"], ["clip.mp4", "a video"]])("%s, %s that breaks off, is a lost connection only while the device is offline", async (name) => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  source.deskFile = async () => ({ ok: true, kind: "large", size: 4, url: "/large" });
  vi.stubGlobal("fetch", vi.fn(async () => new Response(new ReadableStream({ start: (body) => body.error(new TypeError("network")) }))));
  const online = vi.spyOn(navigator, "onLine", "get");
  for (const [on, words] of [[false, /연결 끊김/], [true, /읽기 실패/]] as const) {
    online.mockReturnValue(on);
    const app = await openApp(`#/desk/inbox/${name}`, { source }), screen = await app.findByTestId("screen-file");
    if (name !== "notes.txt") fireEvent.error(await waitFor(() => screen.querySelector("img.desk-image, audio, video")!));
    await within(screen).findByText(words);
    app.unmount();
  }
  online.mockRestore();
});
