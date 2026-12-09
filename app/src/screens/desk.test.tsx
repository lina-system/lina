import { cleanup, render } from "@testing-library/preact";
import { afterEach, expect, test } from "vitest";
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
