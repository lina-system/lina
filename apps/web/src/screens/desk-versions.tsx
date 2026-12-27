import type { ComponentChildren } from "preact";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { Address, Lookup, Version, VersionSource } from "../../../client/src/data/desk-versions";
import type { DeskFile, ReadResult, Source, WriteResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { DESK_WORD, previewOf, sizeLabel } from "../../../client/src/model/desk";
import { dateClock } from "../../../client/src/time";
import { href, linkClick, plainClick } from "../router";
import { useApp, useMedia } from "../ui/parts";
import { FILE_VERSION_WORD as V, FILE_WORDS, REPORT_WORD, SEP, W } from "../../../client/src/words";
import { CheckIcon } from "../ui/icons";
import { Author } from "./desk";
import { CommitIcon, DownloadIcon, FileCodeIcon, PencilIcon, RestoreIcon } from "./desk-icons";
import { fetchContent, useAddress } from "./desk-media";
import "./desk-versions.css";

/** A file in a window's own pane: its bar holds the actions, and its history follows the preview. */
export type Frame = { bar: (actions: ComponentChildren) => ComponentChildren; body: (children: ComponentChildren) => ComponentChildren; preview: ComponentChildren };
/** `download` draws the control that gives the file as it is now, under the label it is handed. */
type FileProps = Address & { file: DeskFile | null; lookup?: Lookup; onChanged: (notice?: string) => void; onFound?: (file: DeskFile) => void; download?: (label: ComponentChildren) => ComponentChildren; frame?: Frame };
type Loaded = Extract<DeskFile, { ok: true }>;
type Draft = { kind: "text"; value: string; original: string } | { kind: "upload"; value: File };
type Conflict = { kind: "unread" } | { kind: "latest"; etag: string; content: string | Blob };
/** The version a file was opened at; without a commit until its history was read (`named`), or when it could not be. */
type Opened = { commit?: string; named?: Promise<void> };
/** `head` is the newest version when the compare was made, which its lines and its restore are about. */
type Panel = { kind: "closed" } | { kind: "compare"; etag: string; commit: string; head: string } | { kind: "editing"; etag: string; from: Opened; draft: Draft; conflict?: Conflict };

/** What was left open on each file, an unsaved edit or a compare, for as long as this sign-in lasts. */
const LEFT = new WeakMap<Source, Map<string, Panel>>();
function leftOpen(source: Source) {
  const left = LEFT.get(source) ?? new Map<string, Panel>();
  LEFT.set(source, left);
  return left;
}
/** An answer still under way keeps the old map, so it cannot bring an edit back for the next person. */
export const clearFileEdits = (source: Source) => { LEFT.delete(source); };
/** The core refused a read of this file: the app token (401), which hides what was typed until the same one is entered, or this person's access to the file (403), which ends the edit too. */
export function fileRefused(store: Store, repo: string, path: string, status: number | undefined) {
  if (status !== 401 && status !== 403) return;
  if (status === 403) LEFT.get(store.source)?.delete(JSON.stringify([repo, path]));
  store.credentialRefused();
}
/** A save or a restore under way, by what was open when it was sent, so that a panel opened again meanwhile waits for the same answer. */
const SENT = new WeakMap<Panel, Promise<WriteResult<unknown>>>();
/** Who asks for the current file wants to see it, not a compare left open on it. An edit stays, and so does a compare whose restore has no answer yet. */
export function dropCompare(source: Source, repo: string, path: string) {
  const left = leftOpen(source), key = JSON.stringify([repo, path]), was = left.get(key);
  if (was?.kind === "compare" && !SENT.has(was)) left.delete(key);
}
export function openCurrent(event: MouseEvent, source: Source, repo: string, path: string) {
  if (plainClick(event)) dropCompare(source, repo, path);
  linkClick(event);
}
/** A text field knows only LF, so line ends alone are no change. */
const lines = (text: string) => text.replace(/\r\n?/g, "\n");
const isChanged = ({ draft }: Extract<Panel, { kind: "editing" }>) => draft.kind === "upload" || lines(draft.original) !== lines(draft.value);
export const hasUnsavedEdit = (source: Source) => [...(LEFT.get(source)?.values() ?? [])].some((panel) => panel.kind === "editing" && isChanged(panel));

/** A file is a draft while any result saved to it is one, and final once every one is. */
export function fileState(lookup: Lookup | undefined, repo: string, path: string): "draft" | "final" | null {
  const saved = lookup?.repo === repo && lookup.path === path ? lookup.artifacts.filter((a) => a.commit) : [];
  return saved.length ? (saved.some((a) => a.kind === "draft") ? "draft" : "final") : null;
}

async function readContent(file: Loaded, text: boolean) {
  const content = file.kind === "bytes" ? file.blob : file.url;
  if (content === null) return null;
  try {
    if (!text) return await fetchContent(content, async (r) => r instanceof Response ? r.blob() : r);
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(await fetchContent(content, (r) => r.arrayBuffer()));
  } catch { return null; }
}

function LatestFile({ blob, name }: { blob: Blob; name: string }) {
  const url = useAddress(blob);
  return url ? <a href={url} download={name}>{V.download}{SEP}{sizeLabel(blob.size)}</a> : null;
}

export function DeskVersions(props: FileProps) {
  const { store } = useApp();
  const { file, repo, path, download, frame } = props, api = store.source.deskVersions;
  if (api && file?.ok && file.etag) return <VersionPanel key={JSON.stringify([repo, path])} {...props} file={file} etag={file.etag} api={api} store={store} />;
  const actions = download ? <div class="file-actions">{download(<>{frame && <DownloadIcon />}{FILE_WORDS.download}</>)}</div> : null;
  return frame ? <>{frame.bar(actions)}{frame.body(frame.preview)}</> : actions;
}

export type ReadFailure = "failed" | "offline" | "denied";
export const failureOf = (result: ReadResult<unknown>): ReadFailure => result.kind !== "failed" ? "failed" : result.denied ? "denied" : result.offline ? "offline" : "failed";
/**
 * A line for what could not be read; reading again helps unless the access was refused. The button stays while it reads,
 * and hands the focus on when it goes: to the line, or without the line to the version on show or the panel.
 */
export function FailedLine({ failure, what, busy, retry }: { failure: ReadFailure; what?: string; busy: boolean; retry: () => void }) {
  const line = useRef<HTMLParagraphElement>(null), asked = useRef(false);
  useLayoutEffect(() => {
    const el = line.current!, panel = el.closest<HTMLElement>(".desk-versions, .desk-file");
    return () => {
      if (!panel || !el.contains(document.activeElement)) return;
      queueMicrotask(() => {
        const shown = panel.querySelector<HTMLElement>(".version-row [aria-pressed=true]:not(:disabled)");
        if (!shown) panel.tabIndex = -1;
        (shown ?? panel).focus({ preventScroll: true });
      });
    };
  }, []);
  useLayoutEffect(() => {
    if (failure === "denied" && asked.current && document.activeElement === document.body) line.current!.focus({ preventScroll: true });
    asked.current = busy;
  }, [failure, busy]);
  return <p class="version-line" role="status" ref={line} tabIndex={-1}>{busy ? W.loading : failure === "offline" ? W.offline : W.readFailed(what)} {failure !== "denied" && <button type="button" class="text-button" aria-disabled={busy} onClick={() => { if (!busy) retry(); }}>{W.retry}</button>}</p>;
}

/** The longest history whose steps are each compared for their line counts: one request a step. */
const COUNTED = 10;

const countRows = (diff: string) => {
  const rows = diffRows(diff), of = (sign: string) => rows.filter((row) => row.sign === sign).length;
  return [of("+"), of("-")] as const;
};

type VersionProps = FileProps & { file: Loaded; etag: string; api: VersionSource; store: Store };

function versionName(path: string, number: number) {
  const name = path.slice(path.lastIndexOf("/") + 1), dot = name.lastIndexOf(".");
  const at = dot > 0 ? dot : name.length;
  return `${name.slice(0, at)}-${REPORT_WORD.version(number)}${name.slice(at)}`;
}

/** What a person or an agent wrote about a version; the core's own words for a save or a restore, and the run id it ends a run's title with, say nothing new. */
export function ownMessage({ message }: Version, path: string) {
  const line = message.split("\n")[0].replace(/ \(run [\da-f-]{36}\)$/, "");
  return line === `Save ${path}` || line.startsWith(`Restore ${path} to `) ? "" : line;
}

/** Every version as a button, the oldest first. A long history scrolls sideways and opens on its newest end. */
export function VersionRow({ versions, shown, disabled, pick }: { versions: readonly Version[]; shown?: Version; disabled?: boolean; pick: (version: Version) => void }) {
  const row = useRef<HTMLDivElement>(null), count = versions.length;
  useLayoutEffect(() => { if (row.current) row.current.scrollLeft = row.current.scrollWidth; }, [count]);
  return <div class="version-row" role="group" aria-label={REPORT_WORD.history} ref={row}>
    {[...versions].reverse().flatMap((v, index) => [
      index ? <span key={`to-${v.commit}`} class="version-step" aria-hidden="true">→</span> : null,
      <button key={v.commit} type="button" disabled={disabled} aria-pressed={v === shown} onClick={() => pick(v)}>
        {v === versions[0] ? REPORT_WORD.currentVersion(count) : REPORT_WORD.version(index + 1)}
      </button>,
    ])}
  </div>;
}

export const VersionLine = ({ version, number }: { version: Version; number: number }) =>
  <p class="version-line" data-testid="version-line">{REPORT_WORD.version(number)}{SEP}{version.author.kind === "person" ? V.person : W.agents}{SEP}{version.author.name}{SEP}<time dateTime={new Date(version.at * 1000).toISOString()}>{dateClock(version.at)}</time></p>;

export function VersionPanel({ repo, path, file, etag, api, store, lookup, onChanged, onFound, download: current, frame }: VersionProps) {
  const [left] = useState(() => leftOpen(store.source)), key = JSON.stringify([repo, path]);
  const [panel, drawPanel] = useState<Panel>(() => {
    const was = left.get(key);
    return !was || (was.kind === "editing" && was.etag !== etag && !isChanged(was)) ? { kind: "closed" } : was;
  });
  function setPanel(next: Panel) {
    if (next.kind === "closed") left.delete(key);
    else left.set(key, next);
    drawPanel(next);
  }
  const opened = useRef<Opened>({}), unnamed = useRef<Opened | null>(opened.current), [versions, setVersions] = useState<readonly Version[] | ReadFailure | null>(null), [reads, setReads] = useState(0), [again, setAgain] = useState(false);
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const [changes, setChanges] = useState<ReadonlyMap<string, readonly [number, number]>>(new Map());
  const address = { repo, path }, preview = previewOf(path), text = preview === "text" || preview === "markdown";
  const draft = fileState(lookup, repo, path) === "draft";
  useEffect(() => {
    let live = true;
    // Only the first history read after the file's own names its version, also for an edit that was left since: a later one may hold a newer version.
    const file = unnamed.current;
    unnamed.current = null;
    const named = api.history({ repo, path }).then((result) => {
      const read = result.kind === "data" && result.data.versions.length ? result.data.versions : failureOf(result);
      if (file && typeof read !== "string") file.commit = read[0].commit;
      if (!live) return;
      setAgain(false);
      setVersions(read);
    });
    if (file) file.named = named;
    return () => { live = false; };
  }, [api, repo, path, reads]);
  const listed = Array.isArray(versions) ? versions : [], count = listed.length;
  const counted = Boolean(frame) && text && count > 1 && count <= COUNTED;
  useEffect(() => {
    if (!counted || !Array.isArray(versions)) return;
    let live = true;
    void Promise.all(versions.slice(0, -1).map(async (version, i) => {
      const result = await api.diff({ repo, path }, versions[i + 1].commit, version.commit);
      return result.kind === "data" ? [[version.commit, countRows(result.data.diff)] as const] : [];
    })).then((steps) => { if (live) setChanges(new Map(steps.flat())); });
    return () => { live = false; };
  }, [api, repo, path, versions, counted]);
  // An edit that was left before its version had a name is drawn again once it has one.
  const [, redraw] = useState(0);
  useEffect(() => { if (panel.kind === "editing" && !panel.from.commit) void panel.from.named?.then(() => redraw((n) => n + 1)); }, []);
  const here = useRef(true);
  useEffect(() => () => { here.current = false; }, []);
  function show(next: Panel) { setPanel(next); setError(""); }
  async function edit() {
    setBusy(true);
    const value = await readContent(file, true);
    if (!here.current) return;
    setBusy(false);
    if (typeof value !== "string") setError(W.readFailed());
    else show({ kind: "editing", etag, from: opened.current, draft: { kind: "text", value, original: value } });
  }
  async function compare(editing: Extract<Panel, { kind: "editing" }>, read?: Loaded) {
    setBusy(true);
    const latest = read ?? await store.source.deskFile(repo, path);
    // A refusal of a sign-in that has ended since says nothing about the one that is here now.
    if (!latest.ok && LEFT.get(store.source) === left && left.get(key) === editing) fileRefused(store, repo, path, latest.status);
    const content = latest.ok ? await readContent(latest, text) : null;
    setBusy(false);
    const now = left.get(key);
    // The panel that was left, or this one, has already put a newer state here.
    if (now !== editing) { if (now) drawPanel(now); return; }
    if (latest.ok && latest.etag && content !== null) {
      show({ ...editing, conflict: { kind: "latest", etag: latest.etag, content } });
      // What stands around the editor is still of the file as it was: it moves on with the text this read found, and the editor stays as it is.
      if (here.current && latest.etag !== etag) {
        opened.current = unnamed.current = {};
        setReads((n) => n + 1);
        onFound?.(latest);
      }
    } else show({ ...editing, conflict: { kind: "unread" } });
  }
  async function write(request: () => Promise<WriteResult<unknown>>, stale: string = V.reopen) {
    const sent = left.get(key), answer = store.write(request, { refresh: false });
    if (sent) SENT.set(sent, answer);
    return answered(answer, sent, stale);
  }
  async function answered(answer: Promise<WriteResult<unknown>>, sent: Panel | undefined, stale: string = V.reopen) {
    setBusy(true);
    setError("");
    const result = await answer;
    if (sent) SENT.delete(sent);
    if (result.ok) {
      if (left.get(key) === sent) left.delete(key);
      if (!left.has(key)) show({ kind: "closed" });
      onChanged();
    } else if (!here.current) return;
    else if (result.status === 412 || result.status === 409) {
      if (panel.kind === "editing") return compare(panel);
      show({ kind: "closed" });
      onChanged(stale);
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
  // The file moved on while the edit was away: both texts show before anything can be saved. Before the paint, so that no answer slips past.
  useLayoutEffect(() => {
    const answer = SENT.get(panel);
    if (answer) void answered(answer, panel);
    else if (panel.kind === "editing" && (panel.conflict?.kind === "latest" ? panel.conflict.etag : panel.etag) !== etag) void compare(panel, file);
  }, []);
  const close = () => show({ kind: "closed" });
  // The API lists the newest first; a version's number counts from the oldest.
  const chosen = panel.kind === "compare" ? listed.findIndex((v) => v.commit === panel.commit) : -1, compared = panel.kind === "compare" && chosen >= 0 ? panel : null;
  const at = Math.max(chosen, 0), shown = listed[at], number = count - at;
  // What was compared stays what it was: a version saved since makes it out of date until the person compares again.
  const head = compared ? listed.findIndex((v) => v.commit === compared.head) : 0, stale = head !== 0, headName = head < 0 ? V.shown : REPORT_WORD.version(count - head);
  const began = panel.kind === "editing" ? listed.findIndex((v) => v.commit === panel.from.commit) : -1;
  const name = path.slice(path.lastIndexOf("/") + 1), editing = panel.kind === "editing", restore = (commit: string, tag: string) => write(() => api.restore({ repo, path, commit }, tag), V.restoreFailed);
  const actions = !editing && <div class="file-actions" data-compare={compared ? true : undefined}>
    {compared ? <>
      <button type="button" class="is-main" disabled={busy || stale} onClick={() => restore(compared.commit, compared.etag)}>{frame && <RestoreIcon />}{V.restoreVersion(number)}</button>
      <button type="button" disabled={busy} onClick={close}>{V.closeCompare}</button>
    </> : <>
      {text ? <button type="button" class="is-main" disabled={busy} onClick={edit}>{frame && <PencilIcon />}{W.edit}</button> : (
        <label class="version-upload">{V.upload}<input type="file" disabled={busy} onChange={(event) => {
          const value = event.currentTarget.files?.[0];
          if (value) show({ kind: "editing", etag, from: opened.current, draft: { kind: "upload", value } });
        }} /></label>
      )}
      {draft && <button type="button" disabled={busy} onClick={() => write(() => api.accept(address))}>{V.accept}</button>}
    </>}
    {current?.(<>{frame && <DownloadIcon />}{count ? V.downloadOf(count) : FILE_WORDS.download}</>)}
    {compared && <button type="button" disabled={busy} onClick={() => download(compared.commit, number)}>{frame && <DownloadIcon />}{V.downloadOf(number)}</button>}
  </div>;
  const barred = frame && !compared && !editing;
  const section = (
    <section class="desk-versions" aria-label={V.label} aria-busy={busy}>
      <div class="version-head">
        <VersionRow versions={listed} shown={shown} disabled={busy || editing} pick={(v) => v === listed[0] ? close() : show({ kind: "compare", etag, commit: v.commit, head: listed[0].commit })} />
        {frame && editing && <span class="version-editing">{DESK_WORD.editing}</span>}
        {shown ? <><VersionLine version={shown} number={number} />{compared && <a class="version-open" href={href({ name: "file", repo, path, commit: compared.commit })} onClick={linkClick}>{V.openVersion(number)}</a>}</>
          : typeof versions === "string" ? <FailedLine failure={versions} what={REPORT_WORD.history} busy={again} retry={() => { setAgain(true); setReads(reads + 1); }} /> : null}
      </div>
      {compared && stale && <div role="status" class="version-conflict" data-testid="compare-stale">
        <strong>{V.outdated(headName, REPORT_WORD.version(count))}</strong>
        <div class="file-actions"><button type="button" disabled={busy} onClick={() => show({ ...compared, etag, head: listed[0].commit })}>{V.compareCurrent}</button></div>
      </div>}
      {compared && text && <Diff key={`${compared.commit} ${compared.head}`} api={api} file={address} from={compared.commit} to={compared.head} label={`${REPORT_WORD.version(number)} → ${headName}`} head={frame && name} />}
      {editing && <Editor name={name} panel={panel} began={began < 0 ? null : count - began} busy={busy} focused={Boolean(frame)} setPanel={setPanel} cancel={close} retry={() => compare(panel)} save={(content, tag) => write(() => api.save(address, content, { kind: "edit", etag: tag }))} />}
      {!barred && actions}
      {error && <p role="alert">{error}</p>}
    </section>
  );
  if (!frame) return section;
  return <>{frame.bar(barred ? actions : null)}{frame.body(<>
    {section}
    {barred || !text ? frame.preview : null}
    {count > 0 && <section class="version-history">
      <h2 class="desk-body-head">{DESK_WORD.history}<span class="desk-count">{count}</span></h2>
      <ol>{listed.map((v, index) => {
        const n = count - index, message = ownMessage(v, path), step = changes.get(v.commit);
        const title = [message, index > 0 && v === shown && DESK_WORD.comparing].filter(Boolean).join(SEP);
        return <li key={v.commit} data-current={index ? undefined : ""}>
          <b>{REPORT_WORD.version(n)}</b>
          <div>{title && <strong>{title}</strong>}<span><Author by={v.author} />{SEP}<time dateTime={new Date(v.at * 1000).toISOString()}>{dateClock(v.at)}</time></span></div>
          {step && step[0] + step[1] > 0 && <Counts added={step[0]} removed={step[1]} />}
          {!index ? <span class="version-end">{DESK_WORD.current}</span>
            : <button type="button" class="version-end" aria-label={V.restoreVersion(n)} disabled={busy || editing} onClick={() => restore(v.commit, etag)}><RestoreIcon />{DESK_WORD.restore}</button>}
        </li>;
      })}</ol>
    </section>}
  </>)}</>;
}

/** The draft as a save writes it, in the line ends the file came with. */
const textBlob = ({ original, value }: Extract<Draft, { kind: "text" }>) => new Blob([original.includes("\r\n") ? value.replace(/\r?\n/g, "\r\n") : value]);

function Editor({ name, panel, began, busy, focused, setPanel, cancel, retry, save }: {
  name: string; panel: Extract<Panel, { kind: "editing" }>; began: number | null; busy: boolean; focused: boolean; setPanel: (next: Panel) => void;
  cancel: () => void; retry: () => void; save: (content: Blob, tag: string) => void;
}) {
  const { draft, conflict } = panel, field = useRef<HTMLTextAreaElement>(null), id = useId();
  const [leaving, setLeaving] = useState(false), keep = useRef<HTMLButtonElement>(null), cancelled = useRef<HTMLButtonElement>(null), asked = useRef(false);
  // The question takes the place of the buttons, so the focus goes to its safe answer and back.
  useLayoutEffect(() => {
    if (leaving) keep.current?.focus();
    else if (asked.current) cancelled.current?.focus();
    asked.current = leaving;
  }, [leaving]);
  const rows = draft.kind === "text" ? lines(draft.value).split("\n") : [];
  // The bar's Edit button leaves with the bar's actions, so the field takes the focus from it.
  useLayoutEffect(() => { if (focused) field.current?.focus({ preventScroll: true }); }, []);
  const unchanged = !isChanged(panel);
  const submit = () => {
    const value = draft.kind === "upload" ? draft.value : textBlob(draft);
    save(value, conflict?.kind === "latest" ? conflict.etag : panel.etag);
  };
  return <div class="version-editor">
    {conflict && <div role="alert" class="version-conflict">
      <strong>{V.changed}</strong>
      {began !== null && <p data-testid="draft-from">{V.draftFrom(REPORT_WORD.version(began))}</p>}
      {conflict.kind === "unread" ? <button disabled={busy} onClick={retry}>{V.readAgain}</button>
        : typeof conflict.content === "string" ? <><p>{V.current}</p><pre class="desk-text">{conflict.content}</pre></>
        : <LatestFile name={name} blob={conflict.content} />}
    </div>}
    {draft.kind === "text" ? <div class="version-draft">
      <label for={id}>{conflict ? V.mine : V.edit}</label><span data-testid="draft-size">{V.draftSize(rows.length, sizeLabel(textBlob(draft).size))}</span>
      {/* The same text under the field gives each line its number, also where a line wraps, and the box its height. */}
      <div class="version-field"><ol aria-hidden="true">{rows.map((line, index) => <li key={index}>{line}</li>)}</ol>
        <textarea id={id} ref={field} disabled={busy} spellcheck={false} value={draft.value} data-saved={lines(draft.original)} onInput={(event) => setPanel({ ...panel, draft: { ...draft, value: event.currentTarget.value } })} /></div>
    </div> : <p data-unsaved>{draft.value.name}{SEP}{sizeLabel(draft.value.size)}</p>}
    {leaving ? <div role="alertdialog" aria-label={V.discardAsk} class="version-conflict">
      <strong>{V.discardAsk}</strong>
      <div class="file-actions">
        <button type="button" ref={keep} disabled={busy} onClick={() => setLeaving(false)}>{V.discardKeep}</button>
        <button type="button" disabled={busy} onClick={cancel}>{V.discard}</button>
      </div>
    </div> : <div class="file-actions">
      <button type="button" class="is-main" disabled={busy || unchanged || conflict?.kind === "unread"} onClick={submit}>{focused && <CheckIcon />}{conflict ? V.saveOver : W.save}</button>
      {/* A chosen file has no copy here once it is let go. */}
      <button type="button" ref={cancelled} disabled={busy} onClick={() => { if (draft.kind === "upload") setLeaving(true); else cancel(); }}>{W.cancel}</button>
    </div>}
  </div>;
}

/** `from` and `to` are the line's numbers in the older and the newer text. */
type DiffRow = { sign: "+" | "-" | "" | "gap"; text: string; from?: number; to?: number };

/** A unified diff as rows: its hunks' lines with their sign, and a gap row between two hunks. Text that is no diff stays as plain rows. */
export function diffRows(diff: string): DiffRow[] {
  const start = diff.startsWith("@@ ") ? 0 : diff.indexOf("\n@@ ") + 1;
  if (!start && !diff.startsWith("@@ ")) return diff.split("\n").map((text) => ({ sign: "", text }));
  let from = 0, to = 0;
  return diff.slice(start).replace(/\n$/, "").split("\n").flatMap((line, index): DiffRow[] => {
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(line);
    if (hunk) { from = Number(hunk[1]); to = Number(hunk[2]); return index ? [{ sign: "gap", text: "" }] : []; }
    if (line.startsWith("\\")) return [];
    const text = line.slice(1);
    return [line[0] === "+" ? { sign: "+", text, to: to++ } : line[0] === "-" ? { sign: "-", text, from: from++ } : { sign: "", text, from: from++, to: to++ }];
  });
}

/** The rows as two columns: a run of removed lines stands level with the added lines that follow it. */
export function diffPairs(rows: readonly DiffRow[]): [DiffRow | null, DiffRow | null][] {
  const pairs: [DiffRow | null, DiffRow | null][] = [];
  let open = 0;
  for (const row of rows) {
    if (row.sign === "-") pairs.push([row, null]);
    else if (row.sign === "+" && open < pairs.length) pairs[open++][1] = row;
    else if (row.sign === "+") { pairs.push([null, row]); open = pairs.length; }
    else { pairs.push([row, row]); open = pairs.length; }
  }
  return pairs;
}

const Sign = ({ sign }: { sign: DiffRow["sign"] }) => <b aria-label={sign === "+" || sign === "-" ? V.signs[sign] : undefined}>{sign === "gap" ? "⋯" : sign}</b>;

const Counts = ({ added, removed }: { added: number; removed: number }) => <span class="version-counts">
  <span class="visually-hidden">{V.added(added)}{SEP}{V.removed(removed)}</span><b data-sign="+" aria-hidden="true">+{added}</b><b data-sign="-" aria-hidden="true">−{removed}</b>
</span>;

/** `head` is the file's name in a window's own pane, which sets the two texts side by side where it is wide enough. */
export function Diff({ api, file, from, to, label, head }: { api: VersionSource; file: Address; from: string; to: string; label: string; head?: string }) {
  const [diff, setDiff] = useState<string | null>(null), [failure, setFailure] = useState<ReadFailure | null>(null), [reads, setReads] = useState(0), [again, setAgain] = useState(false), roomy = useMedia("(min-width: 1200px)");
  useEffect(() => {
    let current = true;
    void api.diff(file, from, to).then((result) => {
      if (!current) return;
      setAgain(false);
      setFailure(result.kind === "data" ? null : failureOf(result));
      if (result.kind === "data") setDiff(result.data.diff);
    });
    return () => { current = false; };
  }, [api, file.repo, file.path, from, to, reads]);
  if (failure) return <FailedLine failure={failure} busy={again} retry={() => { setAgain(true); setReads(reads + 1); }} />;
  if (!diff) return <p class="version-line" role="status">{diff === null ? W.loading : `${label}${SEP}${V.same}`}</p>;
  const rows = diffRows(diff), [added, removed] = countRows(diff);
  return <>
    <p class="version-line" data-testid="version-diff-sum">{head && <CommitIcon />}<b>{label}</b><span class="version-gap">{SEP}</span>{V.added(added)}{SEP}{V.removed(removed)}</p>
    {head && roomy && rows.some((r) => r.from || r.to) ? <div class="version-sides"><header><FileCodeIcon /><span class="one-line">{head}</span><Counts added={added} removed={removed} /></header><table data-testid="version-diff">
      <colgroup><col class="is-number" /><col /><col class="is-number" /><col /></colgroup>
      <thead><tr>{[DESK_WORD.before, DESK_WORD.after].map((side) => <th key={side} scope="colgroup" colSpan={2}>{side}</th>)}</tr></thead>
      <tbody>{diffPairs(rows).map((pair, i) => <tr key={i}>{pair.flatMap((r, side) => [
        <td key={`n${side}`} class="is-number" data-sign={r ? r.sign || undefined : "none"}>{side ? r?.to : r?.from}</td>,
        <td key={side} data-sign={r ? r.sign || undefined : "none"}>{r && <><Sign sign={r.sign} /><span>{r.text}</span></>}</td>,
      ])}</tr>)}</tbody>
    </table></div>
      : <ol class="version-diff" data-testid="version-diff">{rows.map((r, i) => <li key={i} data-sign={r.sign || undefined}><Sign sign={r.sign} /><span>{r.text}</span></li>)}</ol>}
  </>;
}
