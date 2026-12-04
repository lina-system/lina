import { expect, test } from "vitest";
import { deskNodes } from "./desk";

// lina-app#439: a goal's folder in the inbox reads as the goal's title from the tree read, never as its id.
test("a goal's folder is named by the goal's title; a folder with no goal keeps its own name", () => {
  const id = "0f8e2c4a-6b1d-4e3f-9a7c-2d5b8e1f4c60";
  const nodes = deskNodes({
    repo: "inbox",
    entries: [
      { path: id, kind: "folder", goal: { id, title: "싱글 발매 준비" } },
      { path: `${id}/result.md`, kind: "file" },
      { path: "scans", kind: "folder" },
      { path: "quote.pdf", kind: "file" },
    ],
  });
  expect(nodes.map(({ name, path }) => [name, path])).toEqual([
    ["scans", "scans"],
    ["싱글 발매 준비", id],
    ["quote.pdf", "quote.pdf"],
  ]);
  expect(nodes[1].children.map((node) => node.name)).toEqual(["result.md"]);
});
