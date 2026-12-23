import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import type { DeskSearch as Found } from "../../../client/src/data/source";
import { KoreanInput } from "../korean-input";
import { href, linkClick } from "../router";
import { SearchIcon } from "../ui/icons";
import { NoMatch } from "../ui/no-match";
import { useApp } from "../ui/parts";
import { FILE_WORDS, SEP, W } from "../../../client/src/words";
import "./desk-search.css";

type Hit = Found["hits"][number];
type Search =
  | { readonly kind: "idle" }
  | { readonly kind: "searching" }
  | { readonly kind: "hits"; readonly hits: readonly Hit[] }
  | { readonly kind: "none" }
  | { readonly kind: "failed"; readonly offline: boolean };

const IDLE: Search = { kind: "idle" };
/** The keys that open the search over everything (SearchLayer), shown in the empty field. */
const KEYS = /Mac|iP/.test(navigator.platform) ? "⌘K" : "Ctrl K";

/** `folded` puts the field away until it is asked for; one that holds text or a result stays. */
export function DeskSearch({ children, folded = false, focused = false }: { children?: ComponentChildren; folded?: boolean; focused?: boolean }) {
  const { store, wide } = useApp(), [text, setText] = useState(""), [search, setSearch] = useState<Search>(IDLE);
  const running = useRef<AbortController | null>(null);
  const stop = () => { running.current?.abort(); running.current = null; };
  useEffect(() => stop, []);

  const edit = (value: string) => {
    stop(); setText(value);
    setSearch(IDLE);
  };
  const clear = () => edit("");
  const submit = async (event: Event) => {
    event.preventDefault();
    const q = text.trim();
    if (!q) return;
    stop();
    const abort = new AbortController();
    running.current = abort;
    setSearch({ kind: "searching" });
    const result = await store.source.deskSearch(q, abort.signal);
    if (abort.signal.aborted) return;
    running.current = null;
    if (result.kind === "failed" && result.denied) store.credentialRefused();
    if (result.kind !== "data") return setSearch({ kind: "failed", offline: result.kind === "failed" && result.offline });
    const { hits } = result.data;
    setSearch(hits.length ? { kind: "hits", hits } : { kind: "none" });
  };

  return (
    <section class="desk-search" data-testid="desk-search" data-search>
      <form class="desk-search-form" role="search" hidden={folded && !text && search.kind === "idle"} onSubmit={(event) => void submit(event)}>
        <KoreanInput label={FILE_WORDS.search} value={text} onValue={edit} onEscape={clear} autoFocus={focused} inline />
        {wide && !focused && !text && <span class="desk-search-keys" aria-hidden="true"><kbd>{KEYS}</kbd></span>}
        <button type="submit" class={wide ? "desk-search-go" : "settings-save"} aria-label={wide ? W.search : undefined} disabled={!text.trim()}>{wide ? <SearchIcon /> : W.search}</button>
        {text || search.kind !== "idle" ? <button type="button" class="text-button is-plain" onClick={clear}>{W.cancel}</button> : null}
        {children}
      </form>
      <Results search={search} brain={store.get("desk")?.brain?.repo ?? null} onClear={clear} />
    </section>
  );
}

function Results({ search, brain, onClear }: { search: Search; brain: string | null; onClear: () => void }) {
  switch (search.kind) {
    case "idle": return null;
    case "searching": return <p class="empty" role="status" aria-busy="true">{W.loading}</p>;
    case "none": return <NoMatch onClear={onClear} />;
    case "failed": return <p class="empty" role="status">{search.offline ? W.offline : W.readFailed()}</p>;
    case "hits":
      return (
        <ul class="rows desk-search-list" aria-label={FILE_WORDS.search} data-testid="desk-search-hits">
          {search.hits.map((hit) => <HitRow key={`${hit.repo}/${hit.path}:${hit.line ?? ""}`} hit={hit} brain={hit.repo === brain} />)}
        </ul>
      );
  }
}

function HitRow({ hit, brain }: { hit: Hit; brain: boolean }) {
  return (
    <li>
      <a class="desk-search-hit" href={href({ name: "file", repo: hit.repo, path: hit.path })} onClick={e => linkClick(e, "desk")} data-brain={brain ? "true" : undefined} data-testid="desk-search-hit">
        <span class="title">{hit.path.slice(hit.path.lastIndexOf("/") + 1)}</span>
        <span class="sub">{[brain && FILE_WORDS.brain, `${hit.repo}/${hit.path}`].filter(Boolean).join(SEP)}</span>
        {hit.text ? <span class="desk-search-excerpt">{[hit.line !== null && FILE_WORDS.line(hit.line), hit.text].filter(Boolean).join(SEP)}</span> : null}
      </a>
    </li>
  );
}
