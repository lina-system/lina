import { useEffect, useState } from "preact/hooks";
import type { NotebookDetail, NotebookEntries } from "../../../client/src/api/client";
import type { ReadResult } from "../../../client/src/data/source";
import { dateClock } from "../../../client/src/time";
import { agentName, useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { SEP, W } from "../../../client/src/words";
import { prepareTalkDraft } from "./talk";
import "./notebook.css";

function Stamp({ at }: { at: string }) {
  return <time dateTime={at}>{dateClock(Date.parse(at) / 1000)}</time>;
}

type Entry = NotebookDetail["entry"];
const VERDICTS = ["open", "kept", "dropped"] as const;

const Verdict = ({ entry }: { entry: Entry }) => <span class={`note-verdict is-${entry.verdict}`}>{W.verdict[entry.verdict]}</span>;

function Times({ entry, by }: { entry: Entry; by?: string }) {
  return <span class="note-times">{W.openedAt} <Stamp at={entry.opened_at} />{SEP}{W.verdictAt} <Stamp at={entry.verdict_at} />{by && SEP + by}</span>;
}

function countLine(entries: readonly Entry[]): string {
  const counts = VERDICTS.map(verdict => [W.verdict[verdict], entries.filter(entry => entry.verdict === verdict).length] as const);
  return [W.notebookCount(entries.length), ...counts.filter(([, count]) => count).map(([word, count]) => `${word} ${count}`)].join(SEP);
}

function Detail({ entry, tries }: NotebookDetail) {
  const { model, store } = useApp(), side = useSideNav();
  function ask(reopen: boolean) {
    prepareTalkDraft(store, entry.agent, W.notebookRequest(entry.id, reopen));
    side.close(entry.agent, true);
  }
  return <article class="note-page">
    <h3>{entry.idea}</h3>
    <p class="note-meta"><Verdict entry={entry} /><Times entry={entry} by={agentName(model, entry.agent)} /></p>
    <h4>{W.expectedResult}</h4>
    <p><strong>{entry.expected}</strong></p>
    <h4>{W.attempts}</h4>
    {tries.length ? <ol aria-label={W.attempts}>
      {tries.map(attempt => <li key={attempt.turn_id + attempt.tried_at}>
        <span class="note-times"><Stamp at={attempt.tried_at} /></span>
        <strong>{attempt.method}</strong>
        {attempt.changed && <span>{W.changedSince} · {attempt.changed}</span>}
        <span>{attempt.measured}</span>
        <span class="note-times">{[W.notebookSource[attempt.source_kind], attempt.source_id, attempt.span_id].join(SEP)}</span>
      </li>)}
    </ol> : <p class="note-none">{W.noAttempts}</p>}
    <div class="note-actions">
      {entry.verdict !== "open" && <button type="button" class="note-reopen" onClick={() => ask(true)}>{W.reopenIdea}</button>}
      {entry.verdict !== "dropped" && <button type="button" class="note-drop" onClick={() => ask(false)}>{W.dropIdea}</button>}
    </div>
  </article>;
}

export function Notebook({ agent, id }: { agent: string; id?: string }) {
  const { store } = useApp(), open = useOpen();
  const [read, setRead] = useState<ReadResult<NotebookEntries | NotebookDetail> | null>(null);
  const [attempt, retry] = useState(0);
  useEffect(() => {
    let current = true;
    const request = id ? store.source.notebookEntry(agent, id) : store.source.notebook(agent);
    void request.then(result => { if (current) setRead(result); });
    return () => { current = false; };
  }, [agent, id, store, attempt]);
  if (!read) return <p class="empty">{W.loading}</p>;
  if (read.kind !== "data") {
    let error = read.kind === "missing" ? W.notFound : W.notebookFailed;
    if (read.kind === "failed" && read.denied) error = W.notebookDenied;
    if (read.kind === "failed" && read.offline) error = W.offline;
    return <div class="empty" role="alert"><span>{error}</span> <button class="text-button" onClick={() => { setRead(null); retry(attempt + 1); }}>{W.retry}</button></div>;
  }
  if ("entry" in read.data) return <Detail {...read.data} />;
  if (!read.data.entries.length) return <p class="empty">{W.notebookEmpty}</p>;
  return <div class="note-list">
    <p class="note-count">{countLine(read.data.entries)}</p>
    <ul aria-label={W.notebook}>
      {read.data.entries.map(entry => <li key={entry.id}>
        <button type="button" class="note-row" onClick={() => open({ kind: "entry", id: entry.id })}><strong>{entry.idea}</strong><Times entry={entry} /><Verdict entry={entry} /></button>
      </li>)}
    </ul>
  </div>;
}
