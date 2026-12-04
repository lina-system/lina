import { pinnedTodos } from "../model/todos";
import { useApp } from "../ui/parts";
import { W } from "../words";

function scrollerOf(element: Element): HTMLElement {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    const overflow = getComputedStyle(parent).overflowY;
    if (overflow === "auto" || overflow === "scroll") return parent;
  }
  return (document.scrollingElement as HTMLElement | null) ?? document.documentElement;
}

function jumpTo(from: HTMLElement, id: string): void {
  from.closest("details")?.removeAttribute("open");
  const chat = from.closest(".agent-talk");
  if (!chat) return;
  const card = chat.querySelector(`[data-item="${CSS.escape(id)}"]`);
  if (!(card instanceof HTMLElement)) return;
  const scroller = scrollerOf(card);
  const cardRect = card.getBoundingClientRect();
  const scrollerRect = scroller.getBoundingClientRect();
  const delta = cardRect.top - scrollerRect.top - (scrollerRect.height - cardRect.height) / 2;
  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  scroller.scrollTo({ top: scroller.scrollTop + delta, behavior: reduce ? "auto" : "smooth" });
  card.classList.remove("is-marked");
  void card.offsetWidth;
  card.classList.add("is-marked");
}

export function PinnedBar({ agent }: { agent: string }) {
  const { store } = useApp();
  const todos = pinnedTodos(store.record()?.todos ?? [], agent, store.approvals(agent), store.record()?.goals.goals);
  if (!todos.length) return null;
  return (
    <details class="pinned-bar" data-testid="pinned-bar">
      <summary>{`${W.todos} ${todos.length}`}</summary>
      <ul>
        {todos.map((todo) => (
          <li key={todo.id}>
            <button type="button" onClick={(event) => jumpTo(event.currentTarget, todo.id)}>
              {todo.title}
            </button>
          </li>
        ))}
      </ul>
    </details>
  );
}
