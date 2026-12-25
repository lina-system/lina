import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { Lookup } from "../../client/src/data/desk-versions";
import { HttpSource } from "../../client/src/data/http-source";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

test("lookup uses the current login and exact path on each read", async () => {
  let login = "synthetic-first";
  const requests: [string, string | null][] = [];
  const source = new HttpSource("web", { token: () => login, fetch: async (url, options) => {
    requests.push([String(url), new Headers(options?.headers).get("X-Lina-Token")]);
    return new Response(null, { status: requests.length === 1 ? 401 : 403 });
  } });
  const url = "/api/lina/desk/lookup?repo=area&path=G3%2Fa%26b+%231.pdf";
  expect(await source.deskLookup("area", "G3/a&b #1.pdf")).toMatchObject({ kind: "failed", denied: true });
  login = "synthetic-next";
  expect(await source.deskLookup("area", "G3/a&b #1.pdf")).toMatchObject({ kind: "failed", denied: true });
  expect(requests).toEqual([[url, "synthetic-first"], [url, "synthetic-next"]]);
});

test("the file screen reads the mark once on open and once after approval", async () => {
  const scene = new SyntheticSource();
  let kind: "draft" | "final" = "draft";
  const lookup = (): Lookup => ({
    repo: "inbox", path: "G1/changes.md", goals: ["G1"], tasks: ["k-101"], runs: ["r1"],
    artifacts: [{ repo: "inbox", path: "G1/changes.md", goal: "G1", task: "k-101", run: "r1", commit: "saved-draft", kind }],
  });
  const reads: string[] = [];
  const http = new HttpSource("web", { fetch: async (url) => {
    if (String(url).startsWith("/api/lina/desk/history?")) return Response.json({ versions: [{ commit: "saved-draft", at: 60, author: { kind: "agent", name: "Writer" }, message: "Save" }] });
    if (String(url) === "/api/lina/desk/accept") kind = "final";
    else reads.push(String(url));
    return Response.json(lookup());
  } });
  const get = scene.deskFile.bind(scene);
  const source = Object.assign(scene, { deskVersions: http.deskVersions, deskLookup: http.deskLookup });
  source.deskFile = async (repo, path) => {
    const file = await get(repo, path);
    return file.ok ? { ...file, etag: "v1" } : file;
  };
  const files = vi.spyOn(source, "deskFile");
  const app = await openApp("#/desk/inbox/G1/changes.md", { source });
  const file = within(await app.findByTestId("screen-file"));
  const url = "/api/lina/desk/lookup?repo=inbox&path=G1%2Fchanges.md";
  const accept = await file.findByRole("button", { name: "최종 승인" });
  expect(file.getAllByText("초안")).toHaveLength(1);
  expect(reads).toEqual([url]);
  expect(files).toHaveBeenCalledTimes(1);
  fireEvent.click(accept);
  await app.findByText("최종본");
  const updated = within(app.getByTestId("screen-file"));
  expect(updated.queryByRole("button", { name: "최종 승인" })).toBeNull();
  expect(reads).toEqual([url, url]);
  expect(files).toHaveBeenCalledTimes(2);
});

test("a staged run at an existing path has no result, final mark or approval", async () => {
  const source = new SyntheticSource();
  const read = source.deskFile.bind(source);
  source.deskFile = async (repo, path) => {
    const file = await read(repo, path);
    return file.ok ? { ...file, etag: "v1" } : file;
  };
  Object.assign(source, { deskVersions: new HttpSource("web").deskVersions });
  source.deskLookup = async (repo, path) => ({ kind: "data", at: 1, data: {
    repo, path, goals: ["G1"], tasks: ["k-101"], runs: ["r1", "r2"],
    artifacts: [
      { repo, path, goal: "G1", task: "k-101", run: "r1", commit: null, kind: "draft" },
      { repo, path, goal: "G1", task: "k-101", run: "r2", commit: null, kind: "final" },
    ],
  } });
  const app = await openApp("#/desk/inbox/G1/changes.md", { source });
  await app.findByTestId("file-context");
  const file = within(app.getByTestId("screen-file"));
  expect(file.queryByText(/최종본|초안/)).toBeNull();
  expect(file.queryByRole("button", { name: "최종 승인" })).toBeNull();
  expect(file.getAllByRole("link").some((a) => a.getAttribute("href")?.startsWith("#/runs/"))).toBe(false);
});

test("saving and restoring on a Desk link each refresh the file and its mark once", async () => {
  const original = "First verse", edited = "Second verse";
  const versions: string[] = [];
  let content = original;
  const tag = () => `"${(content === original ? "a" : "b").repeat(40)}"`;
  const http = new HttpSource("web", { fetch: async (url, init) => {
    const { pathname } = new URL(String(url), location.href);
    if (pathname.endsWith("/history")) return Response.json({ versions: ["new", "old"].map((commit) => ({ commit, at: 123, author: { kind: "person", name: "Editor" }, message: "Save" })) });
    if (pathname.endsWith("/diff")) return Response.json({ diff: "Compared lines" });
    if (pathname.endsWith("/large-files")) return Response.json({ pointer_threshold: 8 * 1024 * 1024 });
    if (pathname.endsWith("/file") && init?.method !== "PUT") return new Response(content, { headers: { ETag: tag() } });
    versions.push(new Headers(init?.headers).get("If-Match") ?? "");
    if (pathname.endsWith("/restore") && JSON.parse(String(init?.body)).commit === "old") content = original;
    else if (init?.body instanceof Blob) content = await init.body.text();
    else return new Response(null, { status: 400 });
    return Response.json({ commit: "saved" });
  } });
  const source = Object.assign(new SyntheticSource(), { deskVersions: http.deskVersions, deskFile: http.deskFile });
  const files = vi.spyOn(source, "deskFile"), lookups = vi.spyOn(source, "deskLookup");
  const app = await openApp("#/desk/inbox/G1/changes.md", { source });
  const click = async (name: string) => fireEvent.click((await app.findAllByRole("button", { name }))[0]);
  await app.findByText(original);
  const first = tag();
  await click("편집");
  fireEvent.input(await app.findByDisplayValue(original), { target: { value: edited } });
  await click("저장");
  await waitFor(() => expect(lookups).toHaveBeenCalledTimes(2));
  await app.findByText(edited);
  expect(files).toHaveBeenCalledTimes(2);
  const second = tag();
  await click("v1");
  await app.findByText("Compared lines");
  await click("v1 복원");
  await waitFor(() => expect(lookups).toHaveBeenCalledTimes(3));
  await app.findByText(original);
  expect(files).toHaveBeenCalledTimes(3);
  expect(versions).toEqual([first, second]);
});

test.each([["a compare", ["v1", "v1 복원"]], ["the history list", ["v1 복원"]]])("a stale restore from %s shows the latest file with a warning until the reader restores again", async (_, steps) => {
  const first = `"${"a".repeat(40)}"`, latest = `"${"b".repeat(40)}"`;
  const attempts: (string | null)[] = [];
  const http = new HttpSource("web", { fetch: async (url, init) => {
    const { pathname } = new URL(String(url), location.href);
    if (pathname.endsWith("/history")) return Response.json({ versions: ["new", "old"].map((commit) => ({ commit, at: 123, author: { kind: "person", name: "Editor" }, message: "Save" })) });
    if (pathname.endsWith("/diff")) return Response.json({ diff: "Compared lines" });
    if (pathname.endsWith("/restore")) {
      attempts.push(new Headers(init?.headers).get("If-Match"));
      return attempts.length === 1 ? new Response(null, { status: 412 }) : Response.json({ commit: "restored" });
    }
    return new Response(["Initial verse", "Another edit", "Restored verse"][attempts.length], { headers: { ETag: attempts.length ? latest : first } });
  } });
  const source = Object.assign(new SyntheticSource(), { deskVersions: http.deskVersions, deskFile: http.deskFile });
  const files = vi.spyOn(source, "deskFile"), lookups = vi.spyOn(source, "deskLookup");
  const app = await openApp("#/desk/inbox/G1/changes.md", { source });
  const restore = async () => {
    // While a version is compared, both the compare and its history row offer to restore it; the compare's stands first.
    for (const name of steps) fireEvent.click((await app.findAllByRole("button", { name }))[0]);
  };
  await app.findByText("Initial verse");
  await restore();
  await app.findByText("Another edit");
  expect(files).toHaveBeenCalledTimes(2);
  expect(lookups).toHaveBeenCalledTimes(2);
  expect(attempts).toEqual([first]);
  expect(within(app.getByTestId("screen-file")).getByRole("alert").textContent).toContain("복원하지 못함");
  await restore();
  await app.findByText("Restored verse");
  expect(attempts).toEqual([first, latest]);
  expect(within(app.getByTestId("screen-file")).queryByRole("alert")).toBeNull();
});

test.each([[3, ["추가 2줄 · 삭제 1줄", "추가 2줄 · 삭제 1줄", undefined]], [11, []]])("a window's history of %i versions counts each step's lines only while that stays a few requests", async (length, counts) => {
  const asked: string[] = [];
  const versions = Array.from({ length }, (_, i) => ({ commit: `c${length - i}`, at: 60 * (length - i), author: { kind: "person", name: "Editor" }, message: "Save" }));
  const http = new HttpSource("web", { fetch: async (url) => {
    const { pathname, searchParams } = new URL(String(url), location.href);
    if (pathname.endsWith("/history")) return Response.json({ versions });
    if (pathname.endsWith("/file")) return new Response("Verse", { headers: { ETag: `"${"a".repeat(40)}"` } });
    asked.push(`${searchParams.get("from")} ${searchParams.get("to")}`);
    return Response.json({ diff: "@@ -1,2 +1,3 @@\n-old\n+new\n+more\n" });
  } });
  const app = await openApp("#/desk/inbox/G1/changes.md", { source: Object.assign(new SyntheticSource(), { deskVersions: http.deskVersions, deskFile: http.deskFile }) });
  const steps = counts.length ? ["c2 c3", "c1 c2"] : [];
  const history = (await app.findByRole("heading", { name: new RegExp(`^판 기록\\s*${length}$`) })).closest("section")!;
  const read = () => [...history.querySelectorAll("li")].map((row) => row.querySelector(".version-counts .visually-hidden")?.textContent);
  if (counts.length) await waitFor(() => expect(read()).toEqual(counts));
  // The compare asks after every step would have, so once it is drawn the list of requests is complete.
  fireEvent.click(app.getByRole("button", { name: "v1" }));
  await app.findByTestId("version-diff");
  expect(asked).toEqual([...steps, `c1 c${length}`]);
  expect(read()).toEqual(counts.length ? counts : versions.map(() => undefined));
});

test("a window's history names a version by its run's title, without the run's id", async () => {
  const messages = ["Save G1/changes.md", "월간 보고서 (run 2) (run 3f2b8c1e-7a44-4d0b-9c55-0a1b2c3d4e5f)", "Update G1/changes.md (run 3f2b8c1e-7a44-4d0b-9c55-0a1b2c3d4e5f)", "처음 만듦"];
  const http = new HttpSource("web", { fetch: async (url) => {
    const { pathname } = new URL(String(url), location.href);
    if (pathname.endsWith("/history")) return Response.json({ versions: messages.map((message, i) => ({ commit: `c${i}`, at: 600 - i, author: { kind: "agent", name: "Writer" }, message })) });
    if (pathname.endsWith("/file")) return new Response("Verse", { headers: { ETag: `"${"a".repeat(40)}"` } });
    return Response.json({ diff: "" });
  } });
  const app = await openApp("#/desk/inbox/G1/changes.md", { source: Object.assign(new SyntheticSource(), { deskVersions: http.deskVersions, deskFile: http.deskFile }) });
  const history = (await app.findByRole("heading", { name: /^판 기록\s*4$/ })).closest("section")!;
  expect([...history.querySelectorAll("li")].map((row) => row.querySelector("strong")?.textContent)).toEqual([undefined, "월간 보고서 (run 2)", "Update G1/changes.md", "처음 만듦"]);
});
