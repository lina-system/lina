import { render, waitFor, within } from "@testing-library/preact";
import { expect, test } from "vitest";
import { App } from "./app";
import { Store } from "./data/store";
import { SyntheticSource } from "./data/synthetic-source";
import { SEP, W } from "./words";

// lina-app#505: each row of a goal's 결정 shows who made it, by the core's `origin`.

test("a goal's 결정 rows read the person's as written, an agent's with its face, and a default's with one word", async () => {
  window.history.replaceState(null, "", "/app/#/items/G1");
  const source = new SyntheticSource();
  const view = render(<App store={new Store(source)} />);
  const box = await waitFor(() => view.getByTestId("item-decided"));
  const rows = within(box).getAllByTestId("decision-row");
  expect(rows.map((row) => [row.dataset.origin, row.querySelector(".decision-text")?.textContent])).toEqual([
    ["person", "노트는 기능별로 묶는다"],
    ["agent", "내부 변경은 노트에서 뺀다"],
    ["default", `${W.byDefault}${SEP}노트는 문서 폴더에 올린다`],
  ]);
  expect(rows.map((row) => row.querySelector(".mark") !== null)).toEqual([false, true, false]);
  const owner = source.scene.agents.agents.find((each) => each.id === source.scene.rows.find((row) => row.id === "G1")!.agent)!;
  expect(rows[1].querySelector(".mark")?.textContent).toBe(Array.from(owner.name)[0]);
});
