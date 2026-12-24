import type { ComponentChildren } from "preact";
import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { Address, Lookup, Version, VersionSource } from "../../../client/src/data/desk-versions";
import type { DeskFile, WriteResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { previewOf, sizeLabel } from "../../../client/src/model/desk";
import { dateClock } from "../../../client/src/time";
import { useApp } from "../ui/parts";
import { FILE_VERSION_WORD as V, FILE_WORDS, REPORT_WORD, SEP, W } from "../../../client/src/words";
import { fetchContent, useAddress } from "./desk-media";
import "./desk-versions.css";

/** `download` draws the control that gives the file as it is now, under the label it is handed. */
type FileProps = Address & { file: DeskFile | null; lookup?: Lookup; onChanged: (notice?: string) => void; download?: (label: string) => ComponentChildren };
type Loaded = Extract<DeskFile, { ok: true }>;
type Draft = { kind: "text"; value: string; original: string } | { kind: "upload"; value: File };
type Conflict = { kind: "unread" } | { kind: "latest"; etag: string; content: string | Blob };
type Panel = { kind: "closed" } | { kind: "compare"; etag: string; commit: string } | { kind: "editing"; etag: string; draft: Draft; conflict?: Conflict };

/** A file is a draft while any result saved to it is one, and final once every one is. */
export function fileState(lookup: Lookup | undefined, repo: string, path: string): "draft" | "final" | null {
  const saved = lookup?.repo === repo && lookup.path === path ? lookup.artifacts.filter((a) => a.commit) : [];
  return saved.length ? (saved.some((a) => a.kind === "draft") ? "draft" : "final") : null;
}

async function readContent(file: Loaded, text: boolean) {
  const content = file.kind === "bytes" ? file.blob : file.url;
  if (content === null) return null;
  try {
    const loaded = await fetchContent(content);
    if (!text) return loaded instanceof Response ? await loaded.blob() : loaded;
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(await loaded.arrayBuffer());
  } catch { return null; }
}

function LatestFile({ blob, name }: { blob: Blob; name: string }) {
  const url = useAddress(blob);
  return url ? <a href={url} download={name}>{V.download}{SEP}{sizeLabel(blob.size)}</a> : null;
}

export function DeskVersions(props: FileProps) {
  const { store } = useApp();
  const { file, repo, path, download } = props, api = store.source.deskVersions;
  if (api && file?.ok && file.etag) return <VersionPanel key={JSON.stringify([repo, path])} {...props} file={file} etag={file.etag} api={api} store={store} />;
  return download ? <div class="file-actions">{download(FILE_WORDS.download)}</div> : null;
}

type VersionProps = FileProps & { file: Loaded; etag: string; api: VersionSource; store: Store };

function versionName(path: string, number: number) {
  const name = path.slice(path.lastIndexOf("/") + 1), dot = name.lastIndexOf(".");
  const at = dot > 0 ? dot : name.length;
  return `${name.slice(0, at)}-${REPORT_WORD.version(number)}${name.slice(at)}`;
}

export function VersionPanel({ repo, path, file, etag, api, store, lookup, onChanged, download: current }: VersionProps) {
  const [panel, setPanel] = useState<Panel>({ kind: "closed" }), [versions, setVersions] = useState<readonly Version[] | "failed" | null>(null);
  const [busy, setBusy] = useState(false), [error, setError] = useState(""), row = useRef<HTMLDivElement>(null);
  const address = { repo, path }, preview = previewOf(path), text = preview === "text" || preview === "markdown";
  const draft = fileState(lookup, repo, path) === "draft";
  useEffect(() => {
    let live = true;
    void api.history({ repo, path }).then((result) => { if (live) setVersions(result.kind === "data" && result.data.versions.length ? result.data.versions : "failed"); });
    return () => { live = false; };
  }, [api, repo, path]);
  const listed = Array.isArray(versions) ? versions : [], count = listed.length;
  // A long history scrolls sideways and opens on its newest end.
  useLayoutEffect(() => { if (row.current) row.current.scrollLeft = row.current.scrollWidth; }, [count]);
  function show(next: Panel) { setPanel(next); setError(""); }
  async function edit() {
    setBusy(true);
    const value = await readContent(file, true);
    setBusy(false);
    if (typeof value !== "string") setError(W.readFailed());
    else show({ kind: "editing", etag, draft: { kind: "text", value, original: value } });
  }
  async function compare(editing: Extract<Panel, { kind: "editing" }>) {
    setBusy(true);
    const latest = await store.source.deskFile(repo, path);
    const content = latest.ok ? await readContent(latest, text) : null;
    setBusy(false);
    if (latest.ok && latest.etag && content !== null) show({ ...editing, conflict: { kind: "latest", etag: latest.etag, content } });
    else show({ ...editing, conflict: { kind: "unread" } });
  }
  async function write(request: () => Promise<WriteResult<unknown>>) {
    setBusy(true);
    setError("");
    const result = await store.write(request, { refresh: false });
    if (result.ok) {
      show({ kind: "closed" });
      onChanged();
    } else if (result.status === 412 || result.status === 409) {
      if (panel.kind === "editing") return compare(panel);
      onChanged(panel.kind === "compare" ? V.restoreFailed : V.reopen);
    } else setError(result.status === 401 || result.status === 403 ? V.denied : W.saveFailed);
    setBusy(false);
  }
  async function download(commit: string, number: number) {
    setBusy(true);
    setError("");
    const result = await api.download(address, commit);
    if (result.ok) {
      const link = document.createElement("a");
      link.href = URL.createObjectURL(result.blob);
      link.download = versionName(path, number);
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 0);
    } else setError(W.readFailed());
    setBusy(false);
  }
  const close = () => show({ kind: "closed" });
  // The API lists the newest first; a version's number counts from the oldest.
  const at = panel.kind === "compare" ? Math.max(listed.findIndex((v) => v.commit === panel.commit), 0) : 0, shown = listed[at], number = count - at;
  return (
    <section class="desk-versions" aria-label={V.label} aria-busy={busy}>
      <div class="version-row" role="group" aria-label={REPORT_WORD.history} ref={row}>
        {[...listed].reverse().flatMap((v, index) => [
          index ? <span key={`to-${v.commit}`} class="version-step" aria-hidden="true">→</span> : null,
          <button key={v.commit} type="button" disabled={busy || panel.kind === "editing"} aria-pressed={v === shown} onClick={() => v === listed[0] ? close() : show({ kind: "compare", etag, commit: v.commit })}>
            {v === listed[0] ? REPORT_WORD.currentVersion(count) : REPORT_WORD.version(index + 1)}
          </button>,
        ])}
      </div>
      {shown ? <p class="version-line" data-testid="version-line">{REPORT_WORD.version(number)}{SEP}{shown.author.kind === "person" ? V.person : W.agents}{SEP}{shown.author.name}{SEP}<time dateTime={new Date(shown.at * 1000).toISOString()}>{dateClock(shown.at)}</time></p>
        : versions === "failed" ? <p class="version-line" role="status">{W.readFailed(REPORT_WORD.history)}</p> : null}
      {panel.kind === "compare" && text && <Diff api={api} file={address} from={panel.commit} to={listed[0].commit} label={`${REPORT_WORD.version(number)} → ${REPORT_WORD.version(count)}`} />}
      {panel.kind === "editing" && <Editor name={path.slice(path.lastIndexOf("/") + 1)} panel={panel} busy={busy} setPanel={setPanel} cancel={close} retry={() => compare(panel)} save={(content, tag) => write(() => api.save(address, content, { kind: "edit", etag: tag }))} />}
      {panel.kind !== "editing" && <div class="file-actions">
        {panel.kind === "compare" ? <>
          <button type="button" class="is-main" disabled={busy} onClick={() => write(() => api.restore({ repo, path, commit: panel.commit }, panel.etag))}>{V.restoreVersion(number)}</button>
          <button type="button" disabled={busy} onClick={close}>{V.closeCompare}</button>
        </> : <>
          {text ? <button type="button" class="is-main" disabled={busy} onClick={edit}>{W.edit}</button> : (
            <label class="version-upload">{V.upload}<input type="file" disabled={busy} onChange={(event) => {
              const value = event.currentTarget.files?.[0];
              if (value) show({ kind: "editing", etag, draft: { kind: "upload", value } });
            }} /></label>
          )}
          {draft && <button type="button" disabled={busy} onClick={() => write(() => api.accept(address))}>{V.accept}</button>}
        </>}
        {current?.(count ? V.downloadOf(count) : FILE_WORDS.download)}
        {panel.kind === "compare" && <button type="button" disabled={busy} onClick={() => download(panel.commit, number)}>{V.downloadOf(number)}</button>}
      </div>}
      {error && <p role="alert">{error}</p>}
    </section>
  );
}

function Editor({ name, panel, busy, setPanel, cancel, retry, save }: {
  name: string; panel: Extract<Panel, { kind: "editing" }>; busy: boolean; setPanel: (next: Panel) => void;
  cancel: () => void; retry: () => void; save: (content: Blob, tag: string) => void;
}) {
  const { draft, conflict } = panel;
  const unchanged = draft.kind === "text" && draft.original === draft.value;
  const submit = () => {
    const value = draft.kind === "upload" ? draft.value : new Blob([draft.original.includes("\r\n") ? draft.value.replace(/\r?\n/g, "\r\n") : draft.value]);
    save(value, conflict?.kind === "latest" ? conflict.etag : panel.etag);
  };
  return <>
    {conflict && <div role="alert" class="version-conflict">
      <strong>{V.changed}</strong>
      {conflict.kind === "unread" ? <button disabled={busy} onClick={retry}>{V.readAgain}</button>
        : typeof conflict.content === "string" ? <><p>{V.current}</p><pre class="desk-text">{conflict.content}</pre></>
        : <LatestFile name={name} blob={conflict.content} />}
    </div>}
    {draft.kind === "text" ? <label>{V.mine}<textarea disabled={busy} rows={10} value={draft.value} data-saved={draft.original.replace(/\r\n?/g, "\n")} onInput={(event) => setPanel({ ...panel, draft: { ...draft, value: event.currentTarget.value } })} /></label> : <p data-unsaved>{draft.value.name}{SEP}{sizeLabel(draft.value.size)}</p>}
    <div class="file-actions">
      <button type="button" class="is-main" disabled={busy || unchanged || conflict?.kind === "unread"} onClick={submit}>{conflict ? V.saveOver : W.save}</button>
      <button type="button" disabled={busy} onClick={cancel}>{W.cancel}</button>
    </div>
  </>;
}

type DiffRow = { sign: "+" | "-" | "" | "gap"; text: string };

/** A unified diff as rows: its hunks' lines with their sign, and a gap row between two hunks. Text that is no diff stays as plain rows. */
export function diffRows(diff: string): DiffRow[] {
  const start = diff.startsWith("@@ ") ? 0 : diff.indexOf("\n@@ ") + 1;
  if (!start && !diff.startsWith("@@ ")) return diff.split("\n").map((text) => ({ sign: "", text }));
  return diff.slice(start).replace(/\n$/, "").split("\n").flatMap((line, index): DiffRow[] => {
    if (line.startsWith("@@")) return index ? [{ sign: "gap", text: "" }] : [];
    if (line.startsWith("\\")) return [];
    return [{ sign: line[0] === "+" || line[0] === "-" ? line[0] : "", text: line.slice(1) }];
  });
}

function Diff({ api, file, from, to, label }: { api: VersionSource; file: Address; from: string; to: string; label: string }) {
  const [diff, setDiff] = useState<string | null | false>(null);
  useEffect(() => {
    let current = true;
    setDiff(null);
    void api.diff(file, from, to).then((result) => { if (current) setDiff(result.kind === "data" ? result.data.diff : false); });
    return () => { current = false; };
  }, [api, file.repo, file.path, from, to]);
  if (!diff) return <p class="version-line" role="status">{diff === null ? W.loading : diff === false ? W.readFailed() : `${label}${SEP}${V.same}`}</p>;
  const rows = diffRows(diff), count = (sign: string) => rows.filter((r) => r.sign === sign).length;
  return <>
    <p class="version-line" data-testid="version-diff-sum">{[label, V.added(count("+")), V.removed(count("-"))].join(SEP)}</p>
    <ol class="version-diff" data-testid="version-diff">{rows.map((r, i) => <li key={i} data-sign={r.sign || undefined}><b aria-label={r.sign === "+" || r.sign === "-" ? V.signs[r.sign] : undefined}>{r.sign === "gap" ? "⋯" : r.sign}</b><span>{r.text}</span></li>)}</ol>
  </>;
}
