import { cleanup, fireEvent, render, waitFor } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { App } from "../app";
import type { DeskTree } from "../api/client";
import { Store } from "../data/store";
import { SyntheticSource } from "../data/synthetic-source";
import type { DeskNode } from "../model/desk";
import { Nodes } from "./desk";

afterEach(cleanup);

test("an open folder with nothing in it shows the empty label, not an empty list", () => {
  const nodes: DeskNode[] = [{ name: "목표", path: "g", kind: "folder", children: [] }];
  const view = render(
    <ul>
      <Nodes repo="inbox" nodes={nodes} depth={0} open={new Set(["inbox/g"])} toggle={() => {}} />
    </ul>,
  );
  expect(view.container.querySelector("li ul li .empty")).not.toBeNull();
});

test.each([
  ["an area that is its one repository", [{ repo: "home", entries: [] }], "home"],
  ["a repository inside an area", [{ repo: "studio", entries: [] }, { repo: "mix", entries: [] }], "mix"],
])("%s with no entries shows the empty label when opened", async (_name, repos, opened) => {
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: true, media: query, addEventListener() {}, removeEventListener() {} }));
  window.history.replaceState(null, "", "/app/#/desk");
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const tree: DeskTree = { areas: [{ area: repos.length === 1 ? opened : "studio", repos }], inbox: { repo: "inbox", entries: [] } };
  const read = source.read.bind(source);
  source.read = (async (name: string, id?: string) => (name === "desk" ? { kind: "data", data: tree, at: Date.now() / 1000 } : read(name as never, id))) as typeof source.read;
  const view = render(<App store={new Store(source)} />);
  const screen = await waitFor(() => view.getByTestId("screen-desk"));
  const area = tree.areas[0].area;
  fireEvent.click(await waitFor(() => view.getByRole("button", { name: area })));
  if (repos.length > 1) fireEvent.click(await waitFor(() => view.getByRole("button", { name: opened })));
  expect(screen.querySelectorAll(".desk-tree li ul li .empty").length).toBe(1);
  expect(screen.querySelector("ul:empty")).toBeNull();
});
