import { useEffect, useRef, useState } from "preact/hooks";
import type { DeskSearch as Found } from "../data/source";
import { KoreanInput } from "../korean-input";
import { href, linkClick } from "../router";
import { NoMatch } from "../ui/no-match";
import { useApp } from "../ui/parts";
import { FILE_WORDS, W } from "../words";
import "./desk-search.css";

type Hit = Found["hits"][number];
type Search =
  | { readonly kind: "idle" }
  | { readonly kind: "searching" }
  | { readonly kind: "hits"; readonly hits: readonly Hit[] }
  | { readonly kind: "none" }
  | { readonly kind: "failed" };

const IDLE: Search = { kind: "idle" };

export function DeskSearch() {
  const { store } = useApp(), [text, setText] = useState(""), [search, setSearch] = useState<Search>(IDLE);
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
    if (result.kind !== "data") return setSearch({ kind: "failed" });
    const { hits } = result.data;
    setSearch(hits.length ? { kind: "hits", hits } : { kind: "none" });
  };

  return (
    <section class="desk-search" data-testid="desk-search" data-search>
      <form class="desk-search-form" role="search" onSubmit={(event) => void submit(event)}>
        <KoreanInput label={FILE_WORDS.search} value={text} onValue={edit} onEscape={clear} inline />
        <button type="submit" class="text-button" disabled={!text.trim()}>{W.search}</button>
        {text || search.kind !== "idle" ? <button type="button" class="text-button is-plain" onClick={clear}>{W.cancel}</button> : null}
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
    case "failed": return <p class="empty" role="status">{W.readFailed()}</p>;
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
      <a class="desk-search-hit" href={href({ name: "file", repo: hit.repo, path: hit.path })} onClick={linkClick} data-brain={brain ? "true" : undefined} data-testid="desk-search-hit">
        <span class="desk-search-head">
          <span class="desk-search-path">{hit.repo}/{hit.path}</span>
          {brain ? <span class="desk-search-brain">{FILE_WORDS.brain}</span> : null}
        </span>
        {hit.text ? (
          <span class="desk-search-excerpt">
            {hit.line !== null ? <span class="desk-search-line">{hit.line}</span> : null}
            <span class="desk-search-text">{hit.text}</span>
          </span>
        ) : null}
      </a>
    </li>
  );
}
