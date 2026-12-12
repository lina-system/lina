import { cleanup, fireEvent, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import type { Lookup } from "./data/desk-versions";
import { HttpSource } from "./data/http-source";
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
    artifacts: [{ repo: "inbox", path: "G1/changes.md", goal: "G1", task: "k-101", run: "r1", commit: null, kind }],
  });
  const reads: string[] = [];
  const http = new HttpSource("web", { fetch: async (url) => {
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
  const app = await openApp("#/desk/inbox/G1/changes.md", { source });
  const file = within(await app.findByTestId("screen-file"));
  const url = "/api/lina/desk/lookup?repo=inbox&path=G1%2Fchanges.md";
  const accept = await file.findByRole("button", { name: "최종 승인" });
  expect(file.getAllByText("초안")).toHaveLength(1);
  expect(reads).toEqual([url]);
  fireEvent.click(accept);
  await app.findByText("최종본");
  const updated = within(app.getByTestId("screen-file"));
  expect(updated.queryByRole("button", { name: "최종 승인" })).toBeNull();
  expect(reads).toEqual([url, url]);
});
