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
  const click = async (name: string) => fireEvent.click(await app.findByRole("button", { name }));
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
    for (const name of steps) fireEvent.click(await app.findByRole("button", { name }));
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
