import { cleanup, fireEvent, waitFor, within } from "@testing-library/preact";
import { afterEach, expect, test, vi } from "vitest";
import { SyntheticSource } from "./data/synthetic-source";
import { openApp } from "./test/helpers";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test.each([true, false])("a direct link reveals its file and respects a later collapse (wide %s)", async (wide) => {
  const view = await openApp("#/desk/studio/notes/mix/take-1.txt", { wide });
  if (!wide) {
    expect(view.getByTestId("detail-frame").dataset.frame).toBe("page");
    expect(view.queryByTestId("screen-desk")).toBeNull();
    fireEvent.click(view.getByTestId("back"));
  }
  const tree = within(await view.findByTestId("screen-desk"));
  const link = await tree.findByRole("link", { name: "take-1.txt" });
  expect(link.getAttribute("aria-current")).toBe("page");
  expect(tree.getByRole("button", { name: "media" }).getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(tree.getByRole("button", { name: "notes" }));
  await view.store.invalidate([["desk"]]);
  await waitFor(() => expect(tree.queryByRole("link", { name: "take-1.txt" })).toBeNull());
});

test("an inbox link opens the goal folder by path even when it displays a title", async () => {
  const view = await openApp("#/desk/inbox/G1/changes.md");
  const tree = within(await view.findByTestId("screen-desk"));
  await tree.findByRole("link", { name: "changes.md" });
  expect(tree.getByRole("button", { name: "릴리스 노트 정리" }).getAttribute("aria-expanded")).toBe("true");
});

test("an area with several repositories expands only the one in the link", async () => {
  const source = new SyntheticSource({ now: Math.floor(Date.now() / 1000) });
  const read = source.read.bind(source);
  source.read = async (name, id) => {
    const result = await read(name, id);
    if (result.kind === "data" && "areas" in result.data) {
      return { ...result, data: { ...result.data, areas: [{ area: "work", repos: result.data.areas.flatMap((area) => area.repos) }] } };
    }
    return result;
  };
  const view = await openApp("#/desk/home/list.md", { source });
  const tree = within(await view.findByTestId("screen-desk"));
  await tree.findByRole("link", { name: "list.md" });
  expect(tree.getByRole("button", { name: "studio" }).getAttribute("aria-expanded")).toBe("false");
});
