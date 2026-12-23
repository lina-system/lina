import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import type { Address, Version } from "../../../client/src/data/desk-versions";
import { previewOf } from "../../../client/src/model/desk";
import { FILE_VERSION_WORD as V, REPORT_WORD, SEP } from "../../../client/src/words";
import { href, linkClick, navigate } from "../router";
import { OutputFace, useApp } from "../ui/parts";
import { DownloadIcon } from "./desk-icons";
import { Diff, FailedLine, failureOf, type Frame, ownMessage, type ReadFailure, VersionLine, VersionRow } from "./desk-versions";
import { useResultSource } from "./file-context";

export type Saved = Address & { readonly commit: string };
type History = readonly Version[] | ReadFailure | null;

/** The versions of the file `saved` belongs to, newest first, how to read them again and whether that is under way; null until they are read or where there are none to read. */
export function useHistory(saved: Saved | null): readonly [History, () => void, boolean] {
  const { store } = useApp(), api = store.source.deskVersions, [read, setRead] = useState<{ saved: Saved; versions: History } | null>(null), [reads, setReads] = useState(0), [again, setAgain] = useState(false);
  useEffect(() => {
    if (!api || !saved) return;
    let live = true;
    void api.history({ repo: saved.repo, path: saved.path }).then((result) => {
      if (!live) return;
      setAgain(false);
      if (result.kind === "failed" && result.denied) return store.credentialRefused();
      setRead({ saved, versions: result.kind === "data" && result.data.versions.length ? result.data.versions : failureOf(result) });
    });
    return () => { live = false; };
  }, [store, api, saved, reads]);
  return [read && read.saved === saved ? read.versions : null, () => { setAgain(true); setReads(reads + 1); }, again];
}

/** A commit that saved the same bytes again is in no history: its place is unknown, so nothing says it is earlier. */
export const isOlder = (versions: History, { commit }: Saved) => Array.isArray(versions) && versions.findIndex((v) => v.commit === commit) > 0;

/** One version read on its own. `saved` may come after the preview, which stays mounted so that a reading or a playing file goes on. */
export function RevisionPanel({ saved, versions, readAgain, reading, download, frame, preview, toCurrent }: {
  saved: Saved | null; versions: History; readAgain: () => void; reading: boolean; download?: (label: ComponentChildren) => ComponentChildren; frame?: Frame; preview: ComponentChildren; toCurrent: boolean;
}) {
  const { store } = useApp(), api = store.source.deskVersions, [comparing, setComparing] = useState(false);
  if (!saved) return frame ? <>{frame.bar(null)}{frame.body(<>{null}{preview}</>)}</> : <>{null}{preview}</>;
  const { repo, path, commit } = saved, listed = Array.isArray(versions) ? versions : [], at = listed.findIndex((v) => v.commit === commit);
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
  const origin = useResultSource(run, name), [versions] = useHistory(origin?.saved ?? null);
  if (!origin || !Array.isArray(versions)) return null;
  const at = versions.findIndex((v) => v.commit === origin.saved.commit);
  const words = [at >= 0 && REPORT_WORD.version(versions.length - at), isOlder(versions, origin.saved) && V.changed].filter(Boolean);
  return <>{words.join(SEP)}</>;
}

export function ResultFace({ run, name, children }: { run: string; name: string; children?: ComponentChildren }) {
  const [ref, seen] = useSeen<HTMLSpanElement>();
  return <OutputFace name={name} note={<span class="sub" ref={ref}>{seen && <ResultVersion run={run} name={name} />}</span>}>{children}</OutputFace>;
}
