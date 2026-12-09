import { render, waitFor } from "@testing-library/preact";
import { expect, test } from "vitest";
import type { ReportImage } from "../data/source";
import { AgentMark, Ctx, type AppContext } from "./parts";

// lina#105: a picture is read once for the marks that show it together, and read again once they are all gone, so a
// replaced picture is shown and the object address of the old one is released.

/** A core whose picture is a new one at each read, and the addresses the app released. */
function core() {
  const read: string[] = [];
  const released: string[] = [];
  const picture = async (path: string): Promise<ReportImage> => {
    read.push(path);
    const url = `blob:picture-${read.length}`;
    return { ok: true, url, release: () => released.push(url) };
  };
  return { read, released, source: { picture } };
}

function marks(source: ReturnType<typeof core>["source"], agent: string, count: number) {
  const app = { model: { agents: [{ id: agent, avatar: true, index: 0, letter: "L" }] }, store: { source } } as unknown as AppContext;
  const view = render(<Ctx.Provider value={app}>{Array.from({ length: count }, (_, index) => <AgentMark key={index} id={agent} />)}</Ctx.Provider>);
  return { view, drawn: () => [...view.container.querySelectorAll("img")].map((image) => image.getAttribute("src")) };
}

test("a picture replaced while no mark shows it is read again by the next mark, and the old address is released", async () => {
  const { read, released, source } = core();
  const first = marks(source, "ag-replaced", 2);
  await waitFor(() => expect(first.drawn()).toEqual(["blob:picture-1", "blob:picture-1"]));
  // Two marks shown together are one read.
  expect(read).toHaveLength(1);
  expect(released).toEqual([]);

  first.view.unmount();
  await waitFor(() => expect(released).toEqual(["blob:picture-1"]));

  const second = marks(source, "ag-replaced", 1);
  await waitFor(() => expect(second.drawn()).toEqual(["blob:picture-2"]));
  expect(read).toHaveLength(2);
  expect(released).toEqual(["blob:picture-1"]);
});

test("a mark that goes before its picture arrives still releases it", async () => {
  const { read, released, source } = core();
  const { view } = marks(source, "ag-early", 1);
  expect(read).toHaveLength(1);

  view.unmount();

  await waitFor(() => expect(released).toEqual(["blob:picture-1"]));
});
