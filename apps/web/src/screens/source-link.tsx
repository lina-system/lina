import { useEffect, useState } from "preact/hooks";
import type { Source } from "../../../client/src/data/source";
import { SEP, W } from "../../../client/src/words";
import { href, linkClick, plainClick } from "../router";
import type { SideItem } from "../side";
import { useApp } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import "./source-link.css";

const dateOf = (published: string) => published.replaceAll("-", ".");

/** The one line under an answer that rests on a document. The link is read here only, so #153's field has one place to go. */
export function SourceLine({ agent, message }: { agent: string | null; message: string | undefined }) {
  const { store } = useApp(), nav = useSideNav(), link = agent && message ? store.source.sourceLink(agent, message) : undefined;
  if (!agent || !link) return null;
  const side: SideItem = { kind: "source", id: link.span };
  // Beside a goal's thread or the to-do list there is no sidebar: the address opens the agent's chat with the passage.
  const press = (event: MouseEvent) => {
    if (nav.agent !== agent || !plainClick(event)) return linkClick(event);
    event.preventDefault();
    nav.open(agent, side, "chat");
  };
  return (
    <a class="source-line" href={href({ name: "talk", id: agent, side })} onClick={press} data-testid="source-line">
      <span class="source-line-name">{link.name}</span>
      {link.published ? <time dateTime={link.published}>{SEP}{dateOf(link.published)}</time> : null}
    </a>
  );
}

type Read = Awaited<ReturnType<Source["citedPassage"]>>;

function problemOf(read: Exclude<Read, { kind: "data" }>): string {
  if (read.kind === "missing" || read.kind === "unbuilt") return W.notFound;
  if (read.kind === "failed" && read.denied) return W.sourceHidden;
  return read.kind === "failed" && read.offline ? W.offline : W.sourceReadFailed;
}

/** Read again on every open and whenever the chat changes, and kept nowhere else: a source taken back leaves no copy. */
export function CitedPassage({ agent, span }: { agent: string; span: string }) {
  const { store } = useApp(), changes = store.talkWindowChanges(agent);
  const [read, setRead] = useState<Read | null>(null), [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const abort = new AbortController();
    void store.source.citedPassage(agent, span, abort.signal).then((result) => { if (!abort.signal.aborted) setRead(result); });
    return () => abort.abort();
  }, [agent, span, store, changes, attempt]);
  if (!read) return <p class="empty" role="status">{W.loading}</p>;
  if (read.kind !== "data") {
    return (
      <div class="empty" role="alert" data-testid="cited-problem">
        <span>{problemOf(read)}</span>
        {read.kind === "failed" ? <> <button type="button" class="text-button" onClick={() => { setRead(null); setAttempt(attempt + 1); }}>{W.retry}</button></> : null}
      </div>
    );
  }
  const { name, published, text } = read.data;
  return (
    <article class="cited-passage" data-testid="cited-passage">
      <h3 class="detail-title">{name}</h3>
      {published ? <time class="cited-date" dateTime={published}>{dateOf(published)}</time> : null}
      <blockquote class="box-text">{text}</blockquote>
    </article>
  );
}
