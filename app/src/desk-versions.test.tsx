import { fireEvent, render, waitFor } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { HttpSource } from "./data/http-source";
import { VersionPanel } from "./screens/desk-versions";

const address = { repo: "inbox", path: "song & draft.md" };
const etag = `"${"a".repeat(40)}"`, next = `"${"b".repeat(40)}"`;
const original = new Blob(["first line"]);
const file = { ok: true, kind: "bytes", blob: original, size: original.size, etag } as const;
const saved = () => Response.json({ commit: "new" });
const button = (name: string) => ({ name, exact: true });

test("a stale edit keeps the draft and uses the version actually compared on explicit retry", async () => {
  const writes: [string | null, string][] = [], changed = vi.fn();
  const source = new HttpSource("mobile", { fetch: async (url, init) => {
    expect(new URL(String(url), location.href).searchParams.get("path")).toBe(address.path);
    if (init?.method !== "PUT") return new Response("newer line", { headers: { ETag: next } });
    writes.push([new Headers(init.headers).get("If-Match"), init.body instanceof Blob ? await init.body.text() : ""]);
    return writes.length === 1 ? new Response(null, { status: 412 }) : saved();
  } });
  const view = render(<VersionPanel {...address} file={file} etag={etag} source={source} api={source.deskVersions} onChanged={changed} />);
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
  const source = new HttpSource("web", { fetch: async (_, init) => {
    if (init) writes.push(init);
    return new Response(null, { status: writes.length === 1 ? 412 : 403 });
  } });
  const upload = new File([new Uint8Array([0, 255, 1])], "track.bin");
  expect(await source.deskVersions.save(address, upload, { kind: "create" })).toMatchObject({ ok: false, status: 412 });
  const headers = new Headers(writes[0].headers);
  expect(headers.get("If-None-Match")).toBe("*");
  expect(headers.has("If-Match")).toBe(false);
  const view = render(<VersionPanel repo="inbox" path="track.bin" file={file} etag={etag} source={source} api={source.deskVersions} onChanged={changed} />);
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
      { commit: "new", at: 120, author: { kind: "person", name: "Editor" } },
      { commit: "old", at: 60, author: { kind: "agent", name: "Writer" } },
    ] });
    if (pathname.endsWith("/diff")) return Response.json({ diff: `${searchParams.get("from")} to ${searchParams.get("to")}` });
    if (pathname.endsWith("/restore") && init) requests.push(init);
    return saved();
  } });
  const view = render(<VersionPanel {...address} file={file} etag={etag} source={source} api={source.deskVersions} onChanged={changed} />);
  fireEvent.click(view.getByRole("button", button("버전 기록")));
  await view.findByText(/에이전트 · Writer/);
  expect(view.getByText(/사람 · Editor/)).toBeTruthy();
  fireEvent.click(view.getByRole("button", button("최신과 비교")));
  await view.findByText("old to new");
  fireEvent.click(view.getByRole("button", button("새 버전으로 복원")));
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
    expect(String(url)).toMatch(/\/desk\/accept$/);
    expect(JSON.parse(String(init?.body))).toEqual(address);
    return allowed ? Response.json(final) : new Response(null, { status: 403 });
  } });
  const props = { ...address, file, etag, source, api: source.deskVersions, onChanged: changed };
  const view = render(<VersionPanel {...props} lookup={{ ...lookup, repo: "other" }} />);
  expect(view.queryByText("초안")).toBeNull();
  view.rerender(<VersionPanel {...props} lookup={lookup} />);
  fireEvent.click(view.getByRole("button", button("최종 승인")));
  await view.findByRole("alert");
  expect(changed).not.toHaveBeenCalled();
  expect(view.getByText("초안")).toBeTruthy();
  allowed = true;
  fireEvent.click(view.getByRole("button", button("최종 승인")));
  await waitFor(() => expect(changed).toHaveBeenCalledOnce());
  view.rerender(<VersionPanel {...props} lookup={final} />);
  expect(view.getByText("최종본")).toBeTruthy();
  expect(view.queryByRole("button", button("최종 승인"))).toBeNull();
});

test("only signed headers reach large storage and both commit requests use the same precondition", async () => {
  const content = new Blob([new Uint8Array(8 * 1024 * 1024 + 1)]);
  const calls: RequestInit[] = [];
  const source = new HttpSource("web", { token: () => "fixture", fetch: async (_, init) => {
    if (init) calls.push(init);
    return calls.length === 1 ? Response.json({ url: "https://storage.invalid/put", headers: { "x-upload": "signed" } }, { status: 202 }) : saved();
  } });
  expect(await source.deskVersions.save(address, content, { kind: "edit", etag })).toEqual({ ok: true, data: { commit: "new" } });
  expect(calls).toHaveLength(3);
  expect(calls[1]).toMatchObject({ method: "PUT", credentials: "omit", body: content });
  expect(calls[1].headers).toEqual({ "x-upload": "signed" });
  for (const call of [calls[0], calls[2]]) expect(call.headers).toMatchObject({ "If-Match": etag, "X-Lina-Token": "fixture" });
});

test("a failed reload never enables overwriting a version the editor could not read", async () => {
  let readable = false;
  const source = new HttpSource("web", { fetch: async (_, init) => {
    if (init?.method === "PUT") return new Response(null, { status: 409, headers: { ETag: next } });
    return readable ? new Response("fresh", { headers: { ETag: next } }) : new Response(null, { status: 401 });
  } });
  const changed = vi.fn();
  const view = render(<VersionPanel {...address} file={file} etag={etag} source={source} api={source.deskVersions} onChanged={changed} />);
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
