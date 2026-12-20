import { act, cleanup, render } from "@testing-library/preact";
import { useLayoutEffect } from "preact/hooks";
import { afterEach, expect, test, vi } from "vitest";
import { useStickToBottom } from "./stick-to-bottom";

afterEach(() => cleanup());

// The phone's scroller outlives each chat on it: a chat that leaves must take its listeners with it (lina#668).
test("detaching the follower from a scroller that stays removes the listeners it added", async () => {
  const scroller = document.createElement("div");
  document.body.append(scroller);
  const live = new Set<unknown>(), add = scroller.addEventListener.bind(scroller), remove = scroller.removeEventListener.bind(scroller);
  vi.spyOn(scroller, "addEventListener").mockImplementation((type, listener, options) => { live.add(listener); add(type, listener, options); });
  vi.spyOn(scroller, "removeEventListener").mockImplementation((type, listener, options) => { live.delete(listener); remove(type, listener, options); });
  function Chat() {
    const follow = useStickToBottom({ followResize: false });
    useLayoutEffect(() => { follow.scrollRef(scroller); return () => follow.scrollRef(null); }, []);
    return null;
  }
  for (let i = 0; i < 3; i += 1) {
    const view = render(<Chat />);
    expect(live.size).toBe(2);
    await act(async () => view.unmount());
  }
  expect(live.size).toBe(0);
  scroller.remove();
});
