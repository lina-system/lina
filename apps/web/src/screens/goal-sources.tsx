import { useEffect, useState } from "preact/hooks";
import type { Address, Lookup } from "../../../client/src/data/desk-versions";
import type { GoalSources } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { href, linkClick } from "../router";
import { useApp } from "../ui/parts";
import { type GoalSourceResult, setTalkTarget, talkTarget, type TalkTarget } from "../ui/talk-target";
import { SEP, W } from "../../../client/src/words";

const address = (file: Address) => `${file.repo}/${file.path}`;

/** Reads now and again when files or access may have changed: at once for an urgent change, else at most every 3 s.
 *  A read without an answer after 15 s is given up for a new one. Only the latest read's answer is taken, null when it
 *  threw, and none after the returned stop. */
function follow<T>(store: Store, read: () => Promise<T>, take: (answer: T | null) => void): () => void {
  let latest = 0, reading = false, started = 0;
  const again = async () => {
    const ticket = ++latest;
    reading = true;
    started = Date.now();
    const answer = await read().catch(() => null);
    if (ticket !== latest) return;
    reading = false;
    take(answer);
  };
  void again();
  const stop = store.watchView((urgent) => { if (urgent || Date.now() - started >= (reading ? 15_000 : 3000)) void again(); });
  return () => { latest++; stop(); };
}

export function GoalSourcePicker({ agent, target }: { agent: string; target: TalkTarget }) {
  const { store } = useApp(), tree = store.get("desk");
  useEffect(() => { store.ensure([["desk"]]); }, [store]);
  const files = tree ? [tree.inbox, ...tree.areas.flatMap((area) => area.repos)].flatMap(({ repo, entries }) => entries
    .filter((entry) => entry.kind === "file" && (entry.size ?? 0) <= 16384)
    .map(({ path }) => ({ repo, path }))) : [];
  const { id, source } = target;
  const look = async (file: Address) => {
    const [access, read] = await Promise.all([store.source.deskAccess(file), store.source.deskFile(file.repo, file.path)]);
    const version = read.ok && read.kind === "bytes" && read.etag?.match(/^"([a-f0-9]{40}(?:[a-f0-9]{24})?)"$/)?.[1];
    return { access, read, version, listed: access.ok && access.agents.some((entry) => entry.agent === agent) };
  };
  const readSource = async (file: Address): Promise<GoalSourceResult> => {
    const { access, version, listed } = await look(file);
    return access.ok && version ? { kind: "ready", selection: { goal: id, file, identity: access.file, version }, listed } : { kind: "failed" };
  };
  useEffect(() => {
    if (source?.kind !== "ready") return;
    const { selection } = source;
    let { listed } = source;
    return follow(store, () => look(selection.file), (now) => {
      // A read that failed says nothing about the source: the core checks it again when the message is sent.
      if (!now) return;
      const { access, read } = now;
      const lost = (access.ok ? access.file !== selection.identity || (listed && !now.listed) : access.code !== "failed")
        || (read.ok ? now.version !== selection.version : read.status === 404);
      listed ||= now.listed;
      if (lost && talkTarget(store, agent) === target) setTalkTarget(store, agent, { ...target, source: { kind: "failed" } });
    });
  }, [store, agent, target]);
  const choose = (file?: Address) => setTalkTarget(store, agent, file
    ? { kind: "goal", id, source: { kind: "reading", result: readSource(file) } }
    : { kind: "goal", id });
  if (source) return <>
    <button type="button" class="text-button one-line" aria-label={W.sourceClear} onClick={() => choose()}>
      {source.kind === "ready" ? address(source.selection.file) : source.kind === "reading" ? W.sourceLoading : W.sourceFailed} ×
    </button>
    <span class="visually-hidden" role="status">{source.kind === "failed" ? W.sourceFailed : ""}</span>
  </>;
  return files.length ? <select class="goal-source-picker" aria-label={W.sourcePick} value="" onChange={(event) => choose(files.find((file) => address(file) === event.currentTarget.value))}>
    <option value="">{W.sourcePick}</option>
    {files.map((file) => <option key={address(file)} value={address(file)}>{address(file)}</option>)}
  </select> : null;
}

type Link = GoalSources["sources"][number];
const evidence = { attached: W.sourceAttached, sent: W.sourceSent, cited: W.sourceCited };

function Preview({ goal, link }: { goal: string; link: Link }) {
  const { store } = useApp(), [open, setOpen] = useState(false);
  /** Undefined until the first answer; null when the source may not be shown. */
  const [text, setText] = useState<string | null | undefined>(undefined);
  const live = store.live === "open";
  useEffect(() => {
    setText(undefined);
    if (!open || !live) return;
    return follow(store, () => store.source.goalSources(goal, link.instruction), (result) => {
      const current = result?.kind === "data" && result.data.goal === goal && result.data.sources.find((row) => row.instruction === link.instruction);
      const same = current && current.origin && current.origin.commit === link.origin?.commit && current.origin.version === link.origin.version;
      setText(same ? current.text ?? null : null);
    });
  }, [store, goal, link, open, live]);
  useEffect(() => {
    const hide = () => setOpen(false);
    const away = () => { if (document.visibilityState === "hidden") hide(); };
    window.addEventListener("blur", hide);
    document.addEventListener("visibilitychange", away);
    return () => { window.removeEventListener("blur", hide); document.removeEventListener("visibilitychange", away); };
  }, []);
  if (!link.origin) return <span class="sub">{W.sourceHidden}</span>;
  const refused = text === null;
  return <>
    <button type="button" class="text-button wrap-line" onClick={() => setOpen(!open)} aria-expanded={open}>{W.sourceOpen}{!refused && <>{SEP}{link.origin.version.slice(0, 8)}</>}</button>
    {open && live && typeof text === "string" && <pre class="desk-text">{text}</pre>}
    <span class="sub" role="status">{open && (!live || refused) ? W.sourceHidden : ""}</span>
  </>;
}

export function GoalSourceLinks({ goal, lookup, results }: { goal: string; lookup?: Lookup; results?: string }) {
  const { store } = useApp(), [links, setLinks] = useState<Link[]>([]);
  const desk = store.get("desk");
  useEffect(() => {
    const abort = new AbortController();
    setLinks([]);
    void store.source.goalSources(goal, undefined, abort.signal).then((result) => {
      if (!abort.signal.aborted && result.kind === "data" && result.data.goal === goal) setLinks(result.data.sources);
    });
    return () => abort.abort();
  }, [store, goal, lookup, results, desk]);
  if (store.denied) return null;
  return <>{links.map((link) => {
    const files = link.files.filter((file) => file.path.startsWith(`${goal}/`) && (!lookup || (file.repo === lookup.repo && file.path === lookup.path &&
      lookup.artifacts.some((a) => a.goal === goal && a.run === file.run && a.task === file.task && a.commit === file.commit && a.repo === file.repo && a.path === file.path))));
    if (lookup && !files.length) return null;
    return <div class="file-context" key={link.instruction}>
      <Preview goal={goal} link={link} />
      {files.map((file) => <div class="file-link" key={`${file.run}/${file.path}`}>
        {file.evidence && <span>{evidence[file.evidence]}</span>}
        <a href={href({ name: "result", run: file.run, path: file.path.slice(goal.length + 1) })} onClick={linkClick}>{file.path.slice(goal.length + 1)}{SEP}{file.commit.slice(0, 8)}{SEP}{file.version.slice(0, 8)}</a>
      </div>)}
    </div>;
  })}</>;
}
