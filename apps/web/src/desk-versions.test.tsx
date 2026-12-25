import { fireEvent, render, waitFor } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { HttpSource } from "../../client/src/data/http-source";
import { Store } from "../../client/src/data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { readFailure } from "./screens/desk-media";
import { diffPairs, diffRows, fileState, VersionPanel } from "./screens/desk-versions";

const address = { repo: "inbox", path: "song & draft.md" };
const etag = `"${"a".repeat(40)}"`, next = `"${"b".repeat(40)}"`;
const original = new Blob(["first line"]);
const file = { ok: true, kind: "bytes", blob: original, size: original.size, etag } as const;
const saved = () => Response.json({ commit: "new" });
const button = (name: string) => ({ name, exact: true });
/** The core's answer when a save asks which files go to the large-file store. */
const threshold = (url: RequestInfo | URL) => String(url) === "/api/lina/large-files" ? Response.json({ pointer_threshold: 8 * 1024 * 1024 }) : null;

test("a stale edit keeps the draft and uses the version actually compared on explicit retry", async () => {
  const writes: [string | null, string][] = [], changed = vi.fn();
  const source = new HttpSource("mobile", { fetch: async (url, init) => {
    const split = threshold(url);
    if (split) return split;
    expect(new URL(String(url), location.href).searchParams.get("path")).toBe(address.path);
    if (init?.method !== "PUT") return new Response("newer line", { headers: { ETag: next } });
    writes.push([new Headers(init.headers).get("If-Match"), init.body instanceof Blob ? await init.body.text() : ""]);
    return writes.length === 1 ? new Response(null, { status: 412 }) : saved();
  } });
  const view = render(<VersionPanel {...address} file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={changed} />);
  fireEvent.click(view.getByRole("button", button("편집")));
  const draft = await view.findByDisplayValue("first line");
  fireEvent.input(draft, { target: { value: "my line" } });
  fireEvent.click(view.getByRole("button", button("저장")));
  await view.findByText("newer line");
  expect(view.getByDisplayValue("my line")).toBe(draft);
  expect(writes).toEqual([[etag, "my line"]]);
  expect(changed).not.toHaveBeenCalled();
  fireEvent.input(draft, { target: { value: "merged line" } });
  fireEvent.click(view.getByRole("button", button("최신 버전 위에 저장")));
  await waitFor(() => expect(changed).toHaveBeenCalledOnce());
  expect(writes[1]).toEqual([next, "merged line"]);
});

test("create cannot replace an existing file and a revoked write leaves the chosen upload intact", async () => {
  const writes: RequestInit[] = [], changed = vi.fn();
  const source = new HttpSource("web", { fetch: async (url, init) => {
    const split = threshold(url);
    if (split) return split;
    if (init?.method !== "PUT") return new Response(null, { status: 403 });
    writes.push(init);
    return new Response(null, { status: writes.length === 1 ? 412 : 403 });
  } });
  const upload = new File([new Uint8Array([0, 255, 1])], "track.bin");
  expect(await source.deskVersions.save(address, upload, { kind: "create" })).toMatchObject({ ok: false, status: 412 });
  const headers = new Headers(writes[0].headers);
  expect(headers.get("If-None-Match")).toBe("*");
  expect(headers.has("If-Match")).toBe(false);
  const view = render(<VersionPanel repo="inbox" path="track.bin" file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={changed} />);
  fireEvent.change(view.getByLabelText("새 버전 올리기"), { target: { files: [upload] } });
  fireEvent.click(view.getByRole("button", button("저장")));
  await view.findByRole("alert");
  expect(view.getByText(/track.bin/)).toBeTruthy();
  expect(writes[1].body).toBe(upload);
  expect(new Headers(writes[1].headers).get("If-Match")).toBe(etag);
  expect(changed).not.toHaveBeenCalled();
});

test("history compares an older agent version with the newest edit and restores by commit with the original tag", async () => {
  const changed = vi.fn(), requests: RequestInit[] = [];
  const source = new HttpSource("web", { fetch: async (url, init) => {
    const { pathname, searchParams } = new URL(String(url), location.href);
    if (pathname.endsWith("/history")) return Response.json({ versions: [
      { commit: "new", at: 120, author: { kind: "person", name: "Editor" }, message: "Save" },
      { commit: "old", at: 60, author: { kind: "agent", name: "Writer" }, message: "Save" },
    ] });
    if (pathname.endsWith("/diff")) return Response.json({ diff: `${searchParams.get("from")} to ${searchParams.get("to")}` });
    if (pathname.endsWith("/restore") && init) requests.push(init);
    return saved();
  } });
  const view = render(<VersionPanel {...address} file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={changed} />);
  expect((await view.findByTestId("version-line")).textContent).toMatch(/^v2 · 사람 · Editor · /);
  expect(view.getAllByRole("button").filter((b) => b.hasAttribute("aria-pressed")).map((b) => [b.textContent, b.getAttribute("aria-pressed")])).toEqual([["v1", "false"], ["v2 현재", "true"]]);
  fireEvent.click(view.getByRole("button", button("v1")));
  await view.findByText("old to new");
  expect(view.getByTestId("version-line").textContent).toMatch(/^v1 · 에이전트 · Writer · /);
  fireEvent.click(view.getByRole("button", button("v1 복원")));
  await waitFor(() => expect(changed).toHaveBeenCalledOnce());
  expect(JSON.parse(String(requests[0].body))).toEqual({ ...address, commit: "old" });
  expect(new Headers(requests[0].headers).get("If-Match")).toBe(etag);
});

test("only an approved lookup for this file can turn its draft mark into final", async () => {
  let allowed = false;
  const changed = vi.fn();
  const artifact = { ...address, run: "run", goal: "goal", task: "task", commit: "first", kind: "draft" } as const;
  const lookup = { ...address, runs: ["run"], goals: ["goal"], tasks: ["task"], artifacts: [artifact] };
  const final = { ...lookup, artifacts: [{ ...artifact, kind: "final" } as const] };
  const source = new HttpSource("web", { fetch: async (url, init) => {
    if (new URL(String(url), location.href).pathname.endsWith("/history")) return Response.json({ versions: [] });
    expect(String(url)).toMatch(/\/desk\/accept$/);
    expect(JSON.parse(String(init?.body))).toEqual(address);
    return allowed ? Response.json(final) : new Response(null, { status: 403 });
  } });
  const props = { ...address, file, etag, store: new Store(source), api: source.deskVersions, onChanged: changed };
  const view = render(<VersionPanel {...props} lookup={{ ...lookup, repo: "other" }} />);
  expect(view.queryByRole("button", button("최종 승인"))).toBeNull();
  expect([{ ...lookup, repo: "other" }, lookup, final].map((each) => fileState(each, address.repo, address.path))).toEqual([null, "draft", "final"]);
  view.rerender(<VersionPanel {...props} lookup={lookup} />);
  fireEvent.click(view.getByRole("button", button("최종 승인")));
  await view.findByRole("alert");
  expect(changed).not.toHaveBeenCalled();
  expect(view.getByRole("button", button("최종 승인"))).toBeTruthy();
  allowed = true;
  fireEvent.click(view.getByRole("button", button("최종 승인")));
  await waitFor(() => expect(changed).toHaveBeenCalledOnce());
  view.rerender(<VersionPanel {...props} lookup={final} />);
  expect(view.queryByRole("button", button("최종 승인"))).toBeNull();
});

test("a compare counts the lines added and removed and lists them with their signs", async () => {
  const diff = ["--- a", "+++ b", "@@ -1,2 +1,3 @@", " first", "-second", "+2nd", "\\ No newline at end of file", "@@ -9,1 +10,2 @@", " tail", "+third", ""].join("\n");
  expect(diffRows(diff).map((row) => row.sign + row.text)).toEqual(["first", "-second", "+2nd", "gap", "tail", "+third"]);
  expect(diffPairs(diffRows(diff)).map((pair) => pair.map((row) => row && [row.sign ? row.sign + row.text : row.text, row.from ?? row.to]))).toEqual([
    [["first", 1], ["first", 1]], [["-second", 2], ["+2nd", 2]], [["gap", undefined], ["gap", undefined]], [["tail", 9], ["tail", 9]], [null, ["+third", 11]],
  ]);
  expect(diffPairs(diffRows("@@ -1,2 +1,2 @@\n-a\n-b\n+c\n+d\n")).map((pair) => pair.map((row) => row?.text))).toEqual([["a", "c"], ["b", "d"]]);
  expect(diffRows("not a diff")).toEqual([{ sign: "", text: "not a diff" }]);
  const source = new HttpSource("web", { fetch: async (url) => new URL(String(url), location.href).pathname.endsWith("/history")
    ? Response.json({ versions: [{ commit: "new", at: 120, author: { kind: "person", name: "Editor" }, message: "Save" }, { commit: "old", at: 60, author: { kind: "agent", name: "Writer" }, message: "Save" }] })
    : Response.json({ diff }) });
  const view = render(<VersionPanel {...address} file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={vi.fn()} />);
  fireEvent.click(await view.findByRole("button", button("v1")));
  expect((await view.findByTestId("version-diff-sum")).textContent).toBe("v1 → v2 · 추가 2줄 · 삭제 1줄");
  expect([...view.getByTestId("version-diff").children].map((row) => [row.getAttribute("data-sign"), row.textContent])).toEqual([[null, "first"], ["-", "-second"], ["+", "+2nd"], ["gap", "⋯"], [null, "tail"], ["+", "+third"]]);
  fireEvent.click(view.getByRole("button", button("비교 닫기")));
  expect(view.queryByTestId("version-diff")).toBeNull();
});

test("the synthetic Desk keeps a history that a compare reads and a restore adds to", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, take = { repo: "studio", path: "notes/mix/take-1.txt" };
  const versions = async () => { const result = await api.history(take); if (result.kind !== "data") throw new Error("Missing history"); return result.data.versions; };
  const [newest, , oldest] = await versions();
  const opened = await source.deskFile(take.repo, take.path);
  expect(opened.ok && opened.etag).toBe(newest.commit);
  const diff = await api.diff(take, oldest.commit, newest.commit);
  expect(diff.kind === "data" && diffRows(diff.data.diff).map((row) => row.sign + row.text)).toEqual(["take 1", "-vocal -2 dB", "-bass flat", "+vocal -3 dB", "+drums +1 dB"]);
  expect(await api.restore({ ...take, commit: oldest.commit }, oldest.commit)).toMatchObject({ ok: false, status: 412 });
  expect(await api.restore({ ...take, commit: oldest.commit }, newest.commit)).toMatchObject({ ok: true });
  expect(await versions()).toHaveLength(4);
  const restored = await source.deskFile(take.repo, take.path);
  expect(restored.ok && restored.kind === "bytes" && await restored.blob.text()).toBe("take 1\nvocal -2 dB\nbass flat\n");
  expect((await new SyntheticSource().deskFile(take.repo, take.path)).ok).toBe(true);
});

test("only signed headers reach large storage and both commit requests use the same precondition", async () => {
  const content = new Blob([new Uint8Array(8 * 1024 * 1024 + 1)]);
  const calls: RequestInit[] = [];
  const source = new HttpSource("web", { token: () => "fixture", fetch: async (url, init) => {
    const split = threshold(url);
    if (split) return split;
    if (init) calls.push(init);
    return calls.length === 1 ? Response.json({ url: "https://storage.invalid/put", headers: { "x-upload": "signed" } }, { status: 202 }) : saved();
  } });
  expect(await source.deskVersions.save(address, content, { kind: "edit", etag })).toEqual({ ok: true, data: { commit: "new" } });
  expect(calls).toHaveLength(3);
  expect(calls[1]).toMatchObject({ method: "PUT", credentials: "omit", body: content });
  expect(calls[1].headers).toEqual({ "x-upload": "signed" });
  for (const call of [calls[0], calls[2]]) expect(call.headers).toMatchObject({ "If-Match": etag, "X-Lina-Token": "fixture" });
});

test.each([
  ["the external store", "https://storage.invalid/put"],
  ["the built-in store", "/api/lina/large-files/files/put?signature=synthetic"],
])("a save splits files at the threshold the core publishes and sends large ones to %s", async (_, upload) => {
  for (const [limit, status] of [[1_500_000, 200], [8 * 1024 * 1024, 404]]) {
    for (const [size, large] of [[limit - 1, false], [limit, false], [limit + 1, true]] as const) {
      const sent: string[] = [];
      const source = new HttpSource("web", { token: () => "fixture", fetch: async (url, init) => {
        const { pathname } = new URL(String(url), location.href);
        if (pathname === "/api/lina/large-files") {
          expect(init?.headers).toEqual({ "X-Lina-Token": "fixture" });
          return status === 200 ? Response.json({ pointer_threshold: limit }) : new Response(null, { status });
        }
        sent.push(`${init?.method} ${pathname}`);
        return sent.length === 1 && init?.method === "POST" ? Response.json({ url: upload, headers: {} }, { status: 202 }) : saved();
      } });
      expect(await source.deskVersions.save(address, new Blob([new Uint8Array(size)]), { kind: "create" })).toEqual({ ok: true, data: { commit: "new" } });
      const put = `PUT ${new URL(upload, location.href).pathname}`;
      expect(sent).toEqual(large ? ["POST /api/lina/desk/large-file", put, "POST /api/lina/desk/large-file"] : ["PUT /api/lina/desk/file"]);
    }
  }
});

test("a save the core refuses to tell the threshold for writes nothing", async () => {
  const urls: string[] = [];
  const source = new HttpSource("web", { fetch: async (url) => { urls.push(String(url)); return new Response(null, { status: 401 }); } });
  expect(await source.deskVersions.save(address, original, { kind: "create" })).toMatchObject({ ok: false, status: 401 });
  expect(urls).toEqual(["/api/lina/large-files"]);
});

test("a failed reload never enables overwriting a version the editor could not read", async () => {
  let readable = false;
  const source = new HttpSource("web", { fetch: async (url, init) => {
    const split = threshold(url);
    if (split) return split;
    if (init?.method === "PUT") return new Response(null, { status: 409, headers: { ETag: next } });
    return readable ? new Response("fresh", { headers: { ETag: next } }) : new Response(null, { status: 401 });
  } });
  const changed = vi.fn();
  const view = render(<VersionPanel {...address} file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={changed} />);
  fireEvent.click(view.getByRole("button", button("편집")));
  fireEvent.input(await view.findByDisplayValue("first line"), { target: { value: "still here" } });
  fireEvent.click(view.getByRole("button", button("저장")));
  const retry = await view.findByRole("button", button("최신 버전 다시 읽기"));
  expect(view.getByRole("button", button("최신 버전 위에 저장")).hasAttribute("disabled")).toBe(true);
  readable = true;
  fireEvent.click(retry);
  await view.findByText("fresh");
  expect(view.getByDisplayValue("still here")).toBeTruthy();
  expect(changed).not.toHaveBeenCalled();
});

function historySource(file: (commit: string) => Response, requests: Request[]) {
  return new HttpSource("web", { fetch: async (url, init) => {
    const { pathname, searchParams } = new URL(String(url), location.href);
    requests.push(new Request(new URL(String(url), location.href), init));
    if (pathname.endsWith("/history")) return Response.json({ versions: [
      { commit: "new", at: 120, author: { kind: "person", name: "Editor" }, message: "Save" },
      { commit: "old", at: 60, author: { kind: "agent", name: "Writer" }, message: "Save" },
    ] });
    if (pathname.endsWith("/file")) return file(searchParams.get("commit") ?? "");
    return saved();
  } });
}

test("an earlier revision downloads its own bytes under a name that carries its number and changes nothing", async () => {
  const requests: Request[] = [], names: string[] = [];
  const created = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:revision");
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) { names.push(this.download); });
  try {
    const source = historySource((commit) => new Response(commit === "old" ? "first line" : "latest"), requests);
    const view = render(<VersionPanel {...address} file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={vi.fn()} />);
    fireEvent.click(await view.findByRole("button", button("v1")));
    fireEvent.click(await view.findByRole("button", button("v1 받기")));
    await waitFor(() => expect(names).toEqual(["song & draft-v1.md"]));
    const [blob] = created.mock.calls[0];
    expect("text" in blob && await blob.text()).toBe("first line");
    expect(requests.filter((request) => request.method !== "GET")).toEqual([]);
    expect(new URL(requests.at(-1)!.url).searchParams.get("commit")).toBe("old");
  } finally {
    click.mockRestore();
    created.mockRestore();
  }
});

test("a revision the server refuses is not saved and the reader sees the failure", async () => {
  const names: string[] = [];
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) { names.push(this.download); });
  try {
    const source = historySource(() => new Response(null, { status: 403 }), []);
    const view = render(<VersionPanel {...address} file={file} etag={etag} store={new Store(source)} api={source.deskVersions} onChanged={vi.fn()} />);
    fireEvent.click(await view.findByRole("button", button("v1")));
    fireEvent.click(await view.findByRole("button", button("v1 받기")));
    expect((await view.findByRole("alert")).textContent).toBe("읽기 실패");
    expect(names).toEqual([]);
  } finally {
    click.mockRestore();
  }
});

test("a failed history and a failed compare each offer a retry that reads again, and a refusal offers none", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, take = { repo: "studio", path: "notes/mix/take-1.txt" };
  const history = vi.spyOn(api, "history").mockResolvedValueOnce({ kind: "failed", offline: true, at: 0 });
  const diff = vi.spyOn(api, "diff");
  const view = render(<VersionPanel {...take} file={file} etag={etag} store={new Store(source)} api={api} onChanged={vi.fn()} />);
  expect((await view.findByRole("status")).textContent).toContain("연결 끊김");
  fireEvent.click(view.getByRole("button", button("다시 시도")));
  await view.findByRole("button", button("v1"));
  expect(history).toHaveBeenCalledTimes(2);
  expect(view.queryByRole("button", button("다시 시도"))).toBeNull();
  diff.mockResolvedValueOnce({ kind: "failed", offline: false, at: 0 });
  fireEvent.click(view.getByRole("button", button("v1")));
  await waitFor(() => expect(view.getByRole("status").textContent).toContain("읽기 실패"));
  fireEvent.click(view.getByRole("button", button("다시 시도")));
  await view.findByTestId("version-diff");
  view.unmount();
  history.mockResolvedValueOnce({ kind: "failed", offline: false, denied: true, at: 0 });
  const refused = render(<VersionPanel {...take} file={file} etag={etag} store={new Store(source)} api={api} onChanged={vi.fn()} />);
  expect((await refused.findByRole("status")).textContent).toContain("읽기 실패");
  expect(refused.queryByRole("button", button("다시 시도"))).toBeNull();
});

test.each(["{}", "null", "<html>"])("a large-file answer the app cannot use is a failed read, not a lost connection (%s)", async (body) => {
  const source = new HttpSource("web", { fetch: async () => new Response(body, { headers: { "Content-Type": "application/vnd.lina.large-file+json" } }) });
  const read = await source.deskFile("studio", "session.wav");
  expect(read.ok).toBe(false);
  expect(readFailure(read)).toBe("failed");
});

test("a history or a compare that is read again says so, and the focus stays in the panel", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, take = { repo: "studio", path: "notes/mix/take-1.txt" };
  const again = async (name: "history" | "diff") => {
    const read = api[name].bind(api) as (...args: unknown[]) => Promise<unknown>;
    let answer = () => {};
    vi.spyOn(api, name).mockResolvedValueOnce({ kind: "failed", offline: false, at: 0 }).mockImplementationOnce(((...args: unknown[]) => new Promise((resolve) => { answer = () => resolve(read(...args)); })) as never);
    return () => answer();
  };
  let answer = await again("history");
  const view = render(<VersionPanel {...take} file={file} etag={etag} store={new Store(source)} api={api} onChanged={vi.fn()} />);
  const retry = async () => {
    const press = await view.findByRole("button", button("다시 시도"));
    press.focus();
    fireEvent.click(press);
    await waitFor(() => expect(view.getByRole("status").textContent).toContain("불러오는 중"));
    expect(view.container.contains(document.activeElement)).toBe(true);
  };
  await retry();
  answer();
  await view.findByRole("button", button("v1"));
  await waitFor(() => expect(document.activeElement?.textContent).toBe("v3 현재"));
  answer = await again("diff");
  fireEvent.click(view.getByRole("button", button("v1")));
  await retry();
  answer();
  await view.findByTestId("version-diff");
  await waitFor(() => expect(document.activeElement?.textContent).toBe("v1"));
});

test("a history refused after a retry keeps the focus on its line", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!;
  vi.spyOn(api, "history").mockResolvedValueOnce({ kind: "failed", offline: false, at: 0 }).mockResolvedValue({ kind: "failed", denied: true, offline: false, at: 0 });
  const view = render(<VersionPanel repo="studio" path="notes/mix/take-1.txt" file={file} etag={etag} store={new Store(source)} api={api} onChanged={vi.fn()} />);
  const press = await view.findByRole("button", button("다시 시도"));
  press.focus();
  fireEvent.click(press);
  await waitFor(() => expect(view.queryByRole("button", button("다시 시도"))).toBeNull());
  expect(document.activeElement).toBe(view.getByRole("status"));
});

test("a retry that goes away while a text is edited leaves the focus in the panel", async () => {
  const source = new SyntheticSource({ deskVersions: true }), api = source.deskVersions!, read = api.history.bind(api);
  const history = vi.spyOn(api, "history").mockResolvedValue({ kind: "failed", offline: false, at: 0 });
  const view = render(<VersionPanel repo="studio" path="notes/mix/take-1.txt" file={file} etag={etag} store={new Store(source)} api={api} onChanged={vi.fn()} />);
  const press = await view.findByRole("button", button("다시 시도"));
  fireEvent.click(view.getByRole("button", button("편집")));
  await view.findByRole("textbox");
  history.mockImplementation(read);
  press.focus();
  fireEvent.click(press);
  await waitFor(() => expect(view.queryByRole("button", button("다시 시도"))).toBeNull());
  await waitFor(() => expect(document.activeElement).toBe(view.container.querySelector(".desk-versions")));
});
