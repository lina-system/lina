import { pinnedTodos } from "../model/todos";
import { useApp } from "../ui/parts";
import { W } from "../words";

const MARK_MS = 1600;

function scrollerOf(element: Element): HTMLElement {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    const overflow = getComputedStyle(parent).overflowY;
    if (overflow === "auto" || overflow === "scroll") return parent;
  }
  return (document.scrollingElement as HTMLElement | null) ?? document.documentElement;
}

function jumpTo(from: HTMLElement, id: string): void {
  const chat = from.closest(".agent-talk");
  if (!chat) return;
  const card = chat.querySelector(`[data-item-id="${CSS.escape(id)}"], [data-id="${CSS.escape(id)}"]`);
  if (!(card instanceof HTMLElement)) return;
  const scroller = scrollerOf(card);
  const cardRect = card.getBoundingClientRect();
  const scrollerRect = scroller.getBoundingClientRect();
  const delta = cardRect.top - scrollerRect.top - (scrollerRect.height - cardRect.height) / 2;
  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  scroller.scrollTo({ top: scroller.scrollTop + delta, behavior: reduce ? "auto" : "smooth" });
  card.classList.add("is-jumped");
  window.setTimeout(() => card.classList.remove("is-jumped"), MARK_MS);
}

/** The to-dos this agent waits on from the person, folded at the top of its chat (lina-app#296). */
export function PinnedBar({ agent }: { agent: string }) {
  const { store } = useApp();
  const todos = pinnedTodos(store.record()?.todos ?? [], agent);
  if (!todos.length) return null;
  return (
    <details class="pinned-bar" data-testid="pinned-bar">
      <summary>
        <span>{`${W.todos} ${todos.length}`}</span>
        <span class="pinned-preview">{todos[0].title}</span>
      </summary>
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
