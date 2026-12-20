import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
import type { ViewDefinitionDoc } from "../../client/src/api/client";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(cleanup);

const original = { id: "f_pdf", repo: "inbox", path: "G3/contract.pdf" };
const address = "#/desk/inbox/G3/contract.pdf";
const tool: ViewDefinitionDoc = {
  lina_view: 1, id: "view_546f92d8ab11", title: "Review contract", owner: "alpha", goal: "G3",
  sources: { terms: { kind: "files", files: [original] } },
  layout: [{ id: "review", kind: "preview", of: "terms", labels: "shown" }], actions: {},
};

test("a source opens the same saved tool and its originals link leads back to that file", async () => {
  const source = new SyntheticSource();
  source.viewCore.put(tool);
  const app = await openApp(address, { source });
  const context = within(await app.findByTestId("file-context"));
  const link = await context.findByRole("link", { name: tool.title });
  expect(link.getAttribute("href")).toBe(`#/views/${tool.id}`);
  fireEvent.click(link);
  const originals = await app.findByTestId("view-originals");
  expect(location.hash).toBe(`#/views/${tool.id}`);
  fireEvent.click(within(originals).getByText("원본"));
  const file = within(originals).getByText("contract.pdf");
  expect(file.getAttribute("href")).toBe(address);
  fireEvent.click(file);
  await app.findByTestId("file-context");
  expect(location.hash).toBe(address);
});

test("a source stops linking to a tool if access was withdrawn after display", async () => {
  const source = new SyntheticSource();
  source.viewCore.put(tool);
  const app = await openApp(address, { source });
  const context = within(await app.findByTestId("file-context"));
  const link = await context.findByRole("link", { name: tool.title });
  source.viewCore.revoke(tool.id, "terms");
  fireEvent.click(link);
  await waitFor(() => expect(context.queryByText(tool.title)).toBeNull());
  expect(location.hash).toBe(address);
  expect(context.queryByText("도구")).toBeNull();
});

test("a tool also links from the records file it can read", async () => {
  const source = new SyntheticSource();
  const file = { repo: "inbox", path: "G3/terms.json" };
  source.viewCore.put({ ...tool, sources: { terms: { kind: "records", file, fields: {} } }, layout: [] });
  source.deskFile = async () => ({ ok: true, kind: "bytes", size: 2, blob: new Blob(["[]"]) });
  const app = await openApp("#/desk/inbox/G3/terms.json", { source });
  const context = within(await app.findByTestId("file-context"));
  expect((await context.findByText(tool.title)).getAttribute("href")).toBe(`#/views/${tool.id}`);
});

test("only current readable sources match, without revealing hidden or missing files", async () => {
  const source = new SyntheticSource();
  const add = (suffix: string) => ({ ...tool, id: `view_546f92d8ab1${suffix}`, title: `Excluded ${suffix}` });
  source.viewCore.put(add("1"), { terms: { state: "missing" } });
  source.viewCore.put(add("2"), { terms: { state: "ok", files: [{ ...original, version: null }] } });
  source.viewCore.put(add("3"), undefined, { terms: [] });
  source.viewCore.put({ ...add("4"), sources: { terms: { kind: "files", files: [{ ...original, repo: "home" }] } } });
  source.viewCore.put({ ...add("5"), layout: [{ id: "blind", kind: "preview", of: "terms", labels: "hidden" }] });
  source.viewCore.put(add("6"), { terms: { state: "ok", files: [{ ...original, path: "G3/moved.pdf", version: "v2" }] } });
  source.viewCore.put({ ...add("7"), title: "Current tool", sources: { terms: { kind: "files", files: [original] } } });
  const app = await openApp(address, { source });
  const context = within(await app.findByTestId("file-context"));
  await context.findByText("Current tool");
  expect(context.queryByText(/Excluded/)).toBeNull();
  expect(context.getAllByText("도구")).toHaveLength(1);
});
