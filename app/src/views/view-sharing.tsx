// lina#25, #26 v0.7 (proposed): the owner lets one agent read or edit files a view's sources name, and takes that back,
// file by file. What each row shows is what the core answered when read after the calls, never what was sent.
import { useEffect, useState } from "preact/hooks";
import { VIEW_WORD } from "../words";
import { applyAccess, canOf, summary, type AccessCan, type AccessIO, type FileResult } from "./access-model";
import { itemLabel, sourceFiles, type ViewDefinition, type ViewRead } from "./view-model";

export interface Agent { readonly id: string; readonly name: string }
const fileKey = (f: { repo: string; path: string }) => `${f.repo}/${f.path}`;
const CAN_WORD: Readonly<Record<AccessCan, string>> = { read: VIEW_WORD.canRead, edit: VIEW_WORD.canEdit };
const SUMMARY_WORD = { all: VIEW_WORD.shareAll, some: VIEW_WORD.shareSome, none: VIEW_WORD.shareNone } as const;

function resultWord(r: FileResult): string | null {
  if (r.outcome.kind === "applied" || r.outcome.kind === "already") return null;
  if (r.outcome.kind === "unknown") return VIEW_WORD.unchecked;
  return r.outcome.code === "not_owner_device" ? VIEW_WORD.notOwnerDevice : VIEW_WORD.shareNone;
}

export function Sharing({ def, view, hidden, io, agents }: { def: ViewDefinition; view: ViewRead; hidden: ReadonlySet<string>; io: AccessIO; agents: readonly Agent[] }) {
  const others = agents.filter((a) => a.id !== def.owner);
  const files = sourceFiles(def).filter((s) => s.item === null || view.sources[s.source]?.files?.find((f) => f.id === s.item)?.version != null);
  const [agent, setAgent] = useState(others[0]?.id ?? "");
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
  const [now, setNow] = useState<Readonly<Record<string, AccessCan | null | undefined>>>({});
  const [results, setResults] = useState<readonly FileResult[] | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (!agent) return;
    let live = true;
    setResults(null);
    void Promise.all(files.map(async (s) => [fileKey(s.file), canOf(await io.access(s.file).catch(() => ({ ok: false, code: "failed" }) as const), agent)] as const))
      .then((read) => live && setNow(Object.fromEntries(read)));
    return () => { live = false; };
  }, [agent, io, def.id]);
  if (!others.length || !files.length) return null;

  const label = (s: (typeof files)[number]) => (s.item === null ? s.file.path.slice(s.file.path.lastIndexOf("/") + 1) : itemLabel(def, hidden, s.source, s.item, view.sources[s.source]));
  const apply = async (can: AccessCan | null) => {
    setBusy(true);
    const picked = files.filter((s) => chosen.has(fileKey(s.file))).map((s) => s.file);
    const done = await applyAccess(io, picked, { agent, can });
    setNow((n) => ({ ...n, ...Object.fromEntries(done.map((r) => [fileKey(r.file), r.now])) }));
    setResults(done);
    setBusy(false);
  };
  const resultOf = (key: string) => results?.find((r) => fileKey(r.file) === key);
  const none = chosen.size === 0 || busy;
  return (
    <details class="view-sharing" data-testid="view-sharing">
      <summary>{VIEW_WORD.share}</summary>
      <label class="view-field"><span>{VIEW_WORD.agent}</span>
        <select value={agent} onChange={(e) => { setAgent(e.currentTarget.value); setChosen(new Set()); }}>{others.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</select>
      </label>
      <ul class="rows view-share-files">
        {files.map((s) => {
          const key = fileKey(s.file), held = now[key], result = resultOf(key), word = result ? resultWord(result) : null;
          return (
            <li key={key} class="row" data-testid="share-file">
              <label class="view-share-file">
                <input type="checkbox" checked={chosen.has(key)} disabled={busy} onChange={(e) => { const on = e.currentTarget.checked; setChosen((c) => { const n = new Set(c); if (on) n.add(key); else n.delete(key); return n; }); }} />
                <span class="title one-line">{label(s)}</span>
                <span class="sub" data-testid="share-now">{held === undefined ? VIEW_WORD.unchecked : held === null ? "" : CAN_WORD[held]}</span>
              </label>
              {word ? <span class="write-error" data-testid="share-result">{word}</span> : null}
            </li>
          );
        })}
      </ul>
      <div class="view-share-actions">
        <button type="button" class="view-button" disabled={none} onClick={() => void apply("read")}>{VIEW_WORD.allowRead}</button>
        <button type="button" class="view-button" disabled={none} onClick={() => void apply("edit")}>{VIEW_WORD.allowEdit}</button>
        <button type="button" class="view-button is-quiet" disabled={none} onClick={() => void apply(null)}>{VIEW_WORD.revoke}</button>
      </div>
      {results ? <p class="sub" role="status" data-testid="share-summary">{SUMMARY_WORD[summary(results)]}</p> : null}
    </details>
  );
}
