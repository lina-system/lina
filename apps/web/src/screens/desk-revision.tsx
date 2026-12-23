import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import type { Address, Version, VersionSource } from "../../../client/src/data/desk-versions";
import { previewOf } from "../../../client/src/model/desk";
import { FILE_VERSION_WORD as V, REPORT_WORD, SEP } from "../../../client/src/words";
import { href, linkClick, navigate } from "../router";
import { OutputFace, useApp } from "../ui/parts";
import { DownloadIcon } from "./desk-icons";
import { Diff, FailedLine, failureOf, type Frame, ownMessage, type ReadFailure, VersionLine, VersionRow } from "./desk-versions";
import { useResultSource } from "./file-context";

export type Saved = Address & { readonly commit: string };
type History = readonly Version[] | ReadFailure | null;
/** Where a commit stands among a file's versions, newest first (-1: not known), and whether a newer version exists. */
interface Place { readonly at: number; readonly older: boolean }
const NO_PLACE: Place = { at: -1, older: false };

/** A run's one commit covers all its files, so the history of a file it left unchanged lacks it: then the version with the same content is the one it holds. */
async function placeOf(api: VersionSource, { repo, path, commit }: Saved, versions: readonly Version[]): Promise<Place> {
  const listed = versions.findIndex((v) => v.commit === commit);
  if (listed >= 0) return { at: listed, older: listed > 0 };
  for (const [at, version] of versions.entries()) {
    const result = await api.diff({ repo, path }, commit, version.commit);
    if (result.kind !== "data") return { at: -1, older: at > 0 };
    if (!result.data.diff) return { at, older: at > 0 };
  }
  return { at: -1, older: versions.length > 0 };
}

/** The versions of the file `saved` belongs to, newest first, how to read them again, whether that is under way, and the place of `saved`; null until they are read or where there are none to read. */
export function useHistory(saved: Saved | null): readonly [History, () => void, boolean, Place] {
  const { store } = useApp(), api = store.source.deskVersions, [read, setRead] = useState<{ saved: Saved; versions: History; place: Place } | null>(null), [reads, setReads] = useState(0), [again, setAgain] = useState(false);
  useEffect(() => {
    if (!api || !saved) return;
    let live = true;
    void api.history({ repo: saved.repo, path: saved.path }).then(async (result) => {
      if (!live) return;
      if (result.kind === "failed" && result.denied) { setAgain(false); return store.credentialRefused(); }
      const versions = result.kind === "data" && result.data.versions.length ? result.data.versions : failureOf(result);
      const place = typeof versions === "string" ? NO_PLACE : await placeOf(api, saved, versions);
      if (!live) return;
      setAgain(false);
      setRead({ saved, versions, place });
    });
    return () => { live = false; };
  }, [store, api, saved, reads]);
  const now = read?.saved === saved ? read : null;
  return [now?.versions ?? null, () => { setAgain(true); setReads(reads + 1); }, again, now?.place ?? NO_PLACE];
}

/** One version read on its own. `saved` may come after the preview, which stays mounted so that a reading or a playing file goes on. */
export function RevisionPanel({ saved, versions, at, readAgain, reading, download, frame, preview, toCurrent }: {
  saved: Saved | null; versions: History; at: number; readAgain: () => void; reading: boolean; download?: (label: ComponentChildren) => ComponentChildren; frame?: Frame; preview: ComponentChildren; toCurrent: boolean;
}) {
  const { store } = useApp(), api = store.source.deskVersions, [comparing, setComparing] = useState(false);
  if (!saved) return frame ? <>{frame.bar(null)}{frame.body(<>{null}{preview}</>)}</> : <>{null}{preview}</>;
  const { repo, path, commit } = saved, listed = Array.isArray(versions) ? versions : [];
  const shown = listed[at], number = listed.length - at, message = shown && ownMessage(shown, path);
  const kind = previewOf(path), text = kind === "text" || kind === "markdown", current = { name: "file", repo, path } as const;
  const actions = <div class="file-actions">
    {toCurrent && <a class="is-main" href={href(current)} onClick={linkClick}>{REPORT_WORD.newest}</a>}
    {api && text && listed.length > 0 && at !== 0 && <button type="button" aria-expanded={comparing} onClick={() => setComparing(!comparing)}>{comparing ? V.closeCompare : V.compareCurrent}</button>}
    {download?.(<>{frame && <DownloadIcon />}{shown ? V.downloadOf(number) : V.downloadShown}</>)}
  </div>;
  const section = <section class="desk-versions" aria-label={V.label}>
    <div class="version-head">
      <VersionRow versions={listed} shown={shown} pick={(v) => navigate(v === listed[0] ? current : { ...current, commit: v.commit })} />
      {shown ? <VersionLine version={shown} number={number} /> : typeof versions === "string" ? <FailedLine failure={versions} what={REPORT_WORD.history} busy={reading} retry={readAgain} /> : null}
    </div>
    {message && <p class="version-note">{message}</p>}
    {!frame && actions}
    {api && comparing && listed.length > 0 && <Diff key={`${commit} ${listed[0].commit}`} api={api} file={{ repo, path }} from={commit} to={listed[0].commit} label={`${shown ? REPORT_WORD.version(number) : V.shown} → ${REPORT_WORD.version(listed.length)}`} head={frame && path.slice(path.lastIndexOf("/") + 1)} />}
  </section>;
  const body = <>{section}{!comparing && preview}</>;
  return frame ? <>{frame.bar(actions)}{frame.body(body)}</> : body;
}

/** True once the element has scrolled into view, so a long list asks only for what is looked at. */
export function useSeen<T extends Element>() {
  const ref = useRef<T>(null), [seen, setSeen] = useState(false);
  useEffect(() => {
    if (!ref.current) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) { observer.disconnect(); setSeen(true); }
    });
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, []);
  return [ref, seen] as const;
}

function ResultVersion({ run, name }: { run: string; name: string }) {
  const origin = useResultSource(run, name), [versions, , , { at, older }] = useHistory(origin?.saved ?? null);
  if (!origin || !Array.isArray(versions)) return null;
  const words = [at >= 0 && REPORT_WORD.version(versions.length - at), older && V.changed].filter(Boolean);
  return <>{words.join(SEP)}</>;
}

export function ResultFace({ run, name, children }: { run: string; name: string; children?: ComponentChildren }) {
  const [ref, seen] = useSeen<HTMLSpanElement>();
  return <OutputFace name={name} note={<span class="sub" ref={ref}>{seen && <ResultVersion run={run} name={name} />}</span>}>{children}</OutputFace>;
}
