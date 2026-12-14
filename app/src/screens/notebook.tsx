import { useEffect, useState } from "preact/hooks";
import type { NotebookDetail, NotebookEntries } from "../api/client";
import type { ReadResult } from "../data/source";
import { dateClock } from "../time";
import { useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { setTalkTarget } from "../ui/talk-target";
import { W } from "../words";
import { prepareTalkDraft } from "./talk";
import "./notebook.css";

export function NotebookButton() {
  const open = useOpen();
  return <button class="text-button agent-settings-link" onClick={() => open({ kind: "notebook" })}>{W.notebook}</button>;
}

function Stamp({ at }: { at: string }) {
  return <time dateTime={at}>{dateClock(Date.parse(at) / 1000)}</time>;
}

function Idea({ entry }: Pick<NotebookDetail, "entry">) {
  return <span class="lines wrap-line">
    <strong>{entry.idea}</strong>
    <span class="sub">{W.openedAt} <Stamp at={entry.opened_at} /></span>
    <span class="sub"><strong>{W.verdict[entry.verdict]}</strong> · {W.verdictAt} <Stamp at={entry.verdict_at} /></span>
  </span>;
}

function Detail({ entry, tries }: NotebookDetail) {
  const { store } = useApp(), side = useSideNav();
  function ask(reopen: boolean) {
    setTalkTarget(store, entry.agent, null);
    prepareTalkDraft(store.source, entry.agent, W.notebookRequest(entry.id, reopen));
    side.close(entry.agent);
    window.setTimeout(() => document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus());
  }
  return <article class="notebook-detail wrap-line">
    <Idea entry={entry} />
    <div class="lines"><span class="sub">{W.expectedResult}</span><span>{entry.expected}</span></div>
    <h3>{W.attempts}</h3>
    {tries.length ? <ol aria-label={W.attempts} class="history-rows">
      {tries.map(attempt => <li class="lines" key={attempt.turn_id + attempt.tried_at}>
        <span class="sub"><Stamp at={attempt.tried_at} /></span>
        <strong>{attempt.method}</strong>
        {attempt.changed && <span>{W.changedSince} · {attempt.changed}</span>}
        <span>{attempt.measured}</span>
        <span class="sub">{W.notebookSource[attempt.source_kind]} · {attempt.source_id} · {attempt.span_id}</span>
      </li>)}
    </ol> : <span class="sub">{W.noAttempts}</span>}
    <div>
      {entry.verdict !== "dropped" && <button class="text-button" onClick={() => ask(false)}>{W.dropIdea}</button>}
      {entry.verdict !== "open" && <button class="text-button" onClick={() => ask(true)}>{W.reopenIdea}</button>}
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
  return <ul class="rows" aria-label={W.notebook}>
    {read.data.entries.map(entry => <li class="row" key={entry.id}>
      <button class="row-button" onClick={() => open({ kind: "entry", id: entry.id })}><Idea entry={entry} /></button>
    </li>)}
  </ul>;
}
