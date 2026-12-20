import { W } from "../../../client/src/words";

export function NoMatch({ onClear, testid }: { onClear: () => void; testid?: string }) {
  return (
    <div class="no-match">
      <p class="empty" role="status" data-testid={testid}>{W.searchNone}</p>
      <button type="button" class="text-button is-plain" data-testid="search-clear" onClick={(event) => {
        const scope = event.currentTarget.closest("[data-search]");
        onClear();
        scope?.querySelector("input")?.focus();
      }}>{W.searchClear}</button>
    </div>
  );
}
