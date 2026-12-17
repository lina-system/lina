import { useEffect, useState } from "preact/hooks";
import type { Address, Lookup, Version, VersionSource } from "../data/desk-versions";
import type { DeskFile, Source, WriteResult } from "../data/source";
import { previewOf, sizeLabel } from "../model/desk";
import { dateClock } from "../time";
import { useApp } from "../ui/parts";
import { FILE_VERSION_WORD as V, REPORT_WORD, SEP, W } from "../words";
import { fetchContent, useAddress } from "./desk-media";
import "./desk-versions.css";

type FileProps = Address & { file: DeskFile | null; lookup?: Lookup; onChanged: (notice?: string) => void };
type Loaded = Extract<DeskFile, { ok: true }>;
type Draft = { kind: "text"; value: string; original: string } | { kind: "upload"; value: File };
type Conflict = { kind: "unread" } | { kind: "latest"; etag: string; content: string | Blob };
type Panel = { kind: "closed" } | { kind: "history"; etag: string } | { kind: "editing"; etag: string; draft: Draft; conflict?: Conflict };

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
  const { file, repo, path } = props, api = store.source.deskVersions;
  return api && file?.ok && file.etag ? <VersionPanel key={JSON.stringify([repo, path])} {...props} file={file} etag={file.etag} api={api} source={store.source} /> : null;
}

type VersionProps = FileProps & { file: Loaded; etag: string; api: VersionSource; source: Source };

function versionName(path: string, number: number) {
  const name = path.slice(path.lastIndexOf("/") + 1), dot = name.lastIndexOf(".");
  const at = dot > 0 ? dot : name.length;
  return `${name.slice(0, at)}-${REPORT_WORD.version(number)}${name.slice(at)}`;
}

export function VersionPanel({ repo, path, file, etag, api, source, lookup, onChanged }: VersionProps) {
  const [panel, setPanel] = useState<Panel>({ kind: "closed" });
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const address = { repo, path }, preview = previewOf(path), text = preview === "text" || preview === "markdown";
  const artifacts = lookup?.repo === repo && lookup.path === path ? lookup.artifacts.filter((a) => a.commit) : [];
  const draft = artifacts.some((a) => a.kind === "draft");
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
    const latest = await source.deskFile(repo, path);
    const content = latest.ok ? await readContent(latest, text) : null;
    setBusy(false);
    if (latest.ok && latest.etag && content !== null) show({ ...editing, conflict: { kind: "latest", etag: latest.etag, content } });
    else show({ ...editing, conflict: { kind: "unread" } });
  }
  async function write(request: () => Promise<WriteResult<unknown>>) {
    setBusy(true);
    setError("");
    const result = await request();
    if (result.ok) {
      show({ kind: "closed" });
      onChanged();
    } else if (result.status === 412 || result.status === 409) {
      if (panel.kind === "editing") return compare(panel);
      onChanged(panel.kind === "history" ? V.restoreFailed : V.reopen);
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
  return (
    <section class="desk-versions" aria-label={V.label} aria-busy={busy}>
      <div class="version-actions">
        {artifacts.length > 0 && <span class="version-mark">{draft ? V.draft : V.final}</span>}
        {panel.kind === "closed" && draft && <button disabled={busy} onClick={() => write(() => api.accept(address))}>{V.accept}</button>}
        {panel.kind === "closed" && (text ? <button disabled={busy} onClick={edit}>{W.edit}</button> : (
          <label class="version-upload">{V.upload}<input type="file" disabled={busy} onChange={(event) => {
            const value = event.currentTarget.files?.[0];
            if (value) show({ kind: "editing", etag, draft: { kind: "upload", value } });
          }} /></label>
        ))}
        {panel.kind !== "editing" && <button disabled={busy} aria-expanded={panel.kind === "history"} onClick={() => panel.kind === "history" ? close() : show({ kind: "history", etag })}>{REPORT_WORD.history}</button>}
      </div>
      {panel.kind === "editing" && <Editor name={path.slice(path.lastIndexOf("/") + 1)} panel={panel} busy={busy} setPanel={setPanel} cancel={close} retry={() => compare(panel)} save={(content, tag) => write(() => api.save(address, content, { kind: "edit", etag: tag }))} />}
      {panel.kind === "history" && <History api={api} file={address} text={text} busy={busy} restore={(commit) => write(() => api.restore({ repo, path, commit }, panel.etag))} download={download} />}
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
    {conflict && <div role="alert">
      <strong>{V.changed}</strong>
      {conflict.kind === "unread" ? <button disabled={busy} onClick={retry}>{V.readAgain}</button>
        : typeof conflict.content === "string" ? <><p>{V.current}</p><pre class="desk-text">{conflict.content}</pre></>
        : <LatestFile name={name} blob={conflict.content} />}
    </div>}
    {draft.kind === "text" ? <label>{V.mine}<textarea disabled={busy} rows={8} value={draft.value} onInput={(event) => setPanel({ ...panel, draft: { ...draft, value: event.currentTarget.value } })} /></label> : <p>{draft.value.name}{SEP}{sizeLabel(draft.value.size)}</p>}
    <div class="version-actions">
      <button disabled={busy || unchanged || conflict?.kind === "unread"} onClick={submit}>{conflict ? V.saveOver : W.save}</button>
      <button disabled={busy} onClick={cancel}>{W.cancel}</button>
    </div>
  </>;
}

function History({ file, api, text, busy, restore, download }: { file: Address; api: VersionSource; text: boolean; busy: boolean; restore: (commit: string) => void; download: (commit: string, number: number) => void }) {
  const [versions, setVersions] = useState<Version[] | null>(null), [selected, select] = useState<Version | null>(null);
  useEffect(() => {
    let current = true;
    void api.history(file).then((result) => { if (current) setVersions(result.kind === "data" ? result.data.versions : []); });
    return () => { current = false; };
  }, [api, file.repo, file.path]);
  if (!versions?.length) return <p>{versions ? W.readFailed() : W.loading}</p>;
  return <ol>{versions.map((v, index) => <li key={v.commit}>
    <div class="version-actions">
      <span><b class="version-number">{REPORT_WORD.version(versions.length - index)}</b>{SEP}{v.author.kind === "person" ? V.person : W.agents}{SEP}{v.author.name}</span>
      <time dateTime={new Date(v.at * 1000).toISOString()}>{dateClock(v.at)}</time>
      {index === 0 ? <span class="version-mark">{V.latest}</span> : <button disabled={busy} aria-expanded={selected === v} onClick={() => select(selected === v ? null : v)}>{text ? V.compare : V.restore}</button>}
    </div>
    {selected === v && <>
      {text && <Diff api={api} file={file} from={v.commit} to={versions[0].commit} />}
      <div class="version-actions">
        <button disabled={busy} onClick={() => download(v.commit, versions.length - index)}>{V.downloadVersion}</button>
        <button class="version-restore" disabled={busy} onClick={() => restore(v.commit)}>{V.restoreAsNew}</button>
      </div>
    </>}
  </li>)}</ol>;
}

function Diff({ api, file, from, to }: { api: VersionSource; file: Address; from: string; to: string }) {
  const [diff, setDiff] = useState<string | null>(null);
  useEffect(() => {
    let current = true;
    void api.diff(file, from, to).then((result) => { if (current) setDiff(result.kind === "data" ? result.data.diff || V.same : W.readFailed()); });
    return () => { current = false; };
  }, [api, file.repo, file.path, from, to]);
  const start = diff?.indexOf("\n@@ ") ?? -1;
  return <pre class="desk-text">{diff?.slice(start + 1) ?? W.loading}</pre>;
}
