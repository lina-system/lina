import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import type { Address, Version } from "../../../client/src/data/desk-versions";
import { previewOf } from "../../../client/src/model/desk";
import { FILE_VERSION_WORD as V, REPORT_WORD, SEP } from "../../../client/src/words";
import { href, linkClick, navigate } from "../router";
import { OutputFace, useApp } from "../ui/parts";
import { DownloadIcon } from "./desk-icons";
import { Diff, dropCompare, FailedLine, failureOf, type Frame, ownMessage, type ReadFailure, VersionLine, VersionRow } from "./desk-versions";
import { useResultSource } from "./file-context";

export type Saved = Address & { readonly commit: string };
type History = readonly Version[] | ReadFailure | null;
/** Where a commit stands among a file's versions, newest first (-1: not known), whether a newer version exists, and why it could not be found out. */
interface Place { readonly at: number; readonly older: boolean; readonly failure?: ReadFailure }
const NO_PLACE: Place = { at: -1, older: false };

/** The versions of the file `saved` belongs to, newest first, how to read them again, whether that is under way, and the place of `saved`; null until they are read or where there are none to read. */
export function useHistory(saved: Saved | null): readonly [History, () => void, boolean, Place] {
  const { store } = useApp(), api = store.source.deskVersions, [read, setRead] = useState<{ saved: Saved; versions: History; place: Place } | null>(null), [reads, setReads] = useState(0), [again, setAgain] = useState(false);
  useEffect(() => {
    if (!api || !saved) return;
    let live = true;
    const { repo, path, commit } = saved;
    void (async () => {
      const result = await api.history({ repo, path });
      if (!live) return;
      if (result.kind === "failed" && result.denied) { setAgain(false); return store.credentialRefused(); }
      const versions = result.kind === "data" && result.data.versions.length ? result.data.versions : failureOf(result);
      const place = (now: Place) => { setAgain(false); setRead({ saved, versions, place: now }); };
      if (typeof versions === "string") return place(NO_PLACE);
      const listed = versions.findIndex((v) => v.commit === commit);
      if (listed >= 0) return place({ at: listed, older: listed > 0 });
      // A run's one commit covers all its files, so the history of a file it left unchanged lacks it: it holds the version with the same content.
      setRead((was) => ({ saved, versions, place: was?.saved !== saved ? NO_PLACE : typeof was.versions === "string" ? { ...NO_PLACE, failure: was.versions } : was.place }));
      for (const [at, version] of versions.entries()) {
        const compared = await api.diff({ repo, path }, commit, version.commit);
        if (!live) return;
        if (compared.kind === "failed" && compared.denied) { setAgain(false); return store.credentialRefused(); }
        if (compared.kind !== "data") return place({ at: -1, older: at > 0, failure: failureOf(compared) });
        if (!compared.data.diff) return place({ at, older: at > 0 });
        if (!at) setRead((was) => ({ saved, versions, place: { at: -1, older: true, failure: was?.saved === saved ? was.place.failure : undefined } }));
      }
      place({ at: -1, older: true });
    })();
    return () => { live = false; };
  }, [store, api, saved, reads]);
  const now = read?.saved === saved ? read : null;
  return [now?.versions ?? null, () => { setAgain(true); setReads(reads + 1); }, again, now?.place ?? NO_PLACE];
}

/** One version read on its own. `saved` may come after the preview, which stays mounted so that a reading or a playing file goes on. */
export function RevisionPanel({ saved, versions, place: { at, failure }, readAgain, reading, download, frame, preview, newest, toCurrent }: {
  saved: Saved | null; versions: History; place: Place; readAgain: () => void; reading: boolean; download?: (label: ComponentChildren) => ComponentChildren; frame?: Frame; preview: ComponentChildren; newest: ComponentChildren; toCurrent: boolean;
}) {
  const { store } = useApp(), api = store.source.deskVersions, [comparing, setComparing] = useState(false);
  // The same elements stand around the preview alone and beside the newest version: a new parent would restart it.
  // Slides are drawn at the width they find, so they alone start anew.
  const sides = (names?: readonly [string, string]) => <div class={names && "version-pair"} data-testid={names && "version-pair"}>
    <div key={names && saved && previewOf(saved.path) === "slides" ? "beside" : "alone"} role={names && "figure"} aria-label={names?.[0]}>{names && <p class="version-side">{names[0]}</p>}{preview}</div>
    {names && <div role="figure" aria-label={names[1]}><p class="version-side">{names[1]}</p>{newest}</div>}
  </div>;
  if (!saved) return frame ? <>{frame.bar(null)}{frame.body(<>{null}{sides()}</>)}</> : <>{null}{sides()}</>;
  const { repo, path, commit } = saved, listed = Array.isArray(versions) ? versions : [];
  const shown = listed[at], number = listed.length - at, message = shown && ownMessage(shown, path);
  const kind = previewOf(path), text = kind === "text" || kind === "markdown", current = { name: "file", repo, path } as const;
  const comparable = Boolean(api && kind) && listed.length > 0 && at !== 0, open = comparable && comparing, name = shown ? REPORT_WORD.version(number) : V.shown;
  const actions = <div class="file-actions">
    {toCurrent && <a class="is-main" href={href(current)} onClick={(event) => { dropCompare(store.source, repo, path); linkClick(event); }}>{REPORT_WORD.newest}</a>}
    {comparable && <button type="button" aria-expanded={comparing} onClick={() => setComparing(!comparing)}>{comparing ? V.closeCompare : V.compareCurrent}</button>}
    {download?.(<>{frame && <DownloadIcon />}{shown ? V.downloadOf(number) : V.downloadShown}</>)}
  </div>;
  const section = <section class="desk-versions" aria-label={V.label}>
    <div class="version-head">
      <VersionRow versions={listed} shown={shown} pick={(v) => {
        if (v !== listed[0]) return navigate({ ...current, commit: v.commit });
        dropCompare(store.source, repo, path);
        navigate(current);
      }} />
      {shown ? <VersionLine version={shown} number={number} /> : typeof versions === "string" || failure ? <FailedLine failure={typeof versions === "string" ? versions : failure!} what={REPORT_WORD.history} busy={reading} retry={readAgain} /> : null}
    </div>
    {message && <p class="version-note">{message}</p>}
    {!frame && actions}
    {api && open && text && <Diff key={`${commit} ${listed[0].commit}`} api={api} file={{ repo, path }} from={commit} to={listed[0].commit} label={`${name} → ${REPORT_WORD.version(listed.length)}`} head={frame && path.slice(path.lastIndexOf("/") + 1)} />}
  </section>;
  // What has no lines to compare stands beside the file as it is now.
  const body = <>{section}{open && text ? null : sides(open ? [name, REPORT_WORD.currentVersion(listed.length)] : undefined)}</>;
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
