import { fireEvent, render, screen, within } from "@testing-library/preact";
import { expect, test, vi } from "vitest";
import { ItemActions, ReferenceCard, ShareSheet } from "./item-actions";
import { navOrder } from "./nav-order";
import { createPhoneStack, edgeSwipe } from "./phone-stack";

const item = { source: "Feed", title: "Studio notes", firstLine: "Start with the window.", thumbnailUrl: "room.jpg" };

test("Desk follows Timeline in the full menu and precedes Feed in M4", () => {
  expect(navOrder("full")).toEqual(["search", "todo", "scenario", "feed", "timeline", "desk", "conversations", "settings", "nodes", "me"]);
  expect(navOrder("m4")).toEqual(["search", "todo", "desk", "feed", "conversations", "settings", "nodes", "me"]);
});

test("the four actions dispatch once and share identifies its opener", () => {
  const reply = vi.fn(), react = vi.fn(), share = vi.fn(), more = vi.fn();
  render(<ItemActions onReply={reply} onReact={react} onShare={share} onMore={more} />);
  expect(screen.getAllByRole("button")).toHaveLength(4);
  for (const name of ["답글", "반응", "공유", "더보기"]) fireEvent.click(screen.getByRole("button", { name }));
  for (const handler of [reply, react, share, more]) expect(handler).toHaveBeenCalledOnce();
  expect(share).toHaveBeenCalledWith(screen.getByRole("button", { name: "공유" }));
});

test.each(["desktop", "phone"])("%s sharing previews the source before choosing a recipient", (layout) => {
  vi.stubGlobal("innerWidth", layout === "phone" ? 390 : 1280);
  const send = vi.fn(), close = vi.fn();
  const anchor = document.createElement("button");
  render(<div data-layout={layout}>
    <ShareSheet item={item} anchor={anchor} agents={[{ id: "a", name: "Lina", face: "L" }]}
      onSend={send} onClose={close} onCopyLink={vi.fn()} onSave={vi.fn()} onTodo={vi.fn()} />
  </div>);
  const surface = screen.getByRole(layout === "phone" ? "region" : "dialog", { name: "공유" });
  const dialog = within(surface);
  if (layout === "phone") {
    expect(surface.dataset.frame).toBe("page");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(surface.querySelector(".canon-handle, .canon-cancel")).toBeNull();
    expect(getComputedStyle(surface).animationName).not.toContain("sheet-up");
    expect(dialog.getByRole("button", { name: "뒤로" })).toBeTruthy();
  }
  expect(dialog.getByText(item.title)).toBeTruthy();
  expect(dialog.getByText(item.source)).toBeTruthy();
  for (const name of ["링크 복사", "데스크에 저장", "할 일로"]) expect(dialog.getByRole("button", { name })).toBeTruthy();
  fireEvent.click(dialog.getByRole("button", { name: "Lina" }));
  expect(send).toHaveBeenCalledWith("a");
  expect(close).toHaveBeenCalledOnce();
});

test("the reference shows the excerpt and opens the original item", () => {
  const open = vi.fn();
  render(<ReferenceCard item={item} onOpen={open} />);
  const card = screen.getByRole("button", { name: /Feed Studio notes Start with the window/ });
  expect(card.querySelector("img")?.getAttribute("src")).toBe(item.thumbnailUrl);
  fireEvent.click(card);
  expect(open).toHaveBeenCalledOnce();
});

test("back restores independent scroll positions for each visit, including repeated routes", () => {
  const stack = createPhoneStack("feed");
  const list = document.createElement("div");
  list.scrollTop = 320;
  list.scrollLeft = 11;
  stack.push("article", { list });
  stack.push("feed", {});
  list.scrollTop = 90;
  stack.push("comments", { list });
  const restored = document.createElement("div");
  expect(stack.back()).toBe("feed");
  stack.restore({ list: restored });
  expect(restored.scrollTop).toBe(90);
  expect(stack.back()).toBe("article");
  expect(stack.back()).toBe("feed");
  stack.restore({ list: restored });
  expect([restored.scrollLeft, restored.scrollTop]).toEqual([11, 320]);
  expect(stack.back()).toBeUndefined();
});

test("edge swipe requires 40% distance or speed strictly above 0.45 px/ms", () => {
  const swipe = (dx: number, ms: number, start = 32, dy = 0) => {
    const drag = edgeSwipe({ clientX: start, clientY: 0, timeStamp: 0 }, 390);
    drag?.move({ clientX: start + dx, clientY: dy, timeStamp: ms });
    return drag?.finish(ms) ?? false;
  };
  expect(swipe(155, 500)).toBe(false);
  expect(swipe(156, 500)).toBe(true);
  expect(swipe(45, 100)).toBe(false);
  expect(swipe(46, 100)).toBe(true);
  expect(swipe(156, 500, 33)).toBe(false);
  expect(swipe(46, 100, 0, 80)).toBe(false);
});
