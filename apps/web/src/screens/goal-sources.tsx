import { useEffect, useState } from "preact/hooks";
import type { Address, Lookup } from "../../../client/src/data/desk-versions";
import type { GoalSources } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { href, linkClick } from "../router";
import { Box, useApp } from "../ui/parts";
import { type GoalSourceResult, setTalkTarget, talkTarget, type TalkTarget } from "../ui/talk-target";
import { SEP, W } from "../../../client/src/words";

const address = (file: Address) => `${file.repo}/${file.path}`;

/** Reads now and again when files or access may have changed: at once for an urgent change, else at most every 3 s.
 *  A read without an answer after 15 s no longer holds back the next one. An answer is taken unless a later read has
 *  already answered, null when the read threw, and none after the returned stop. */
function follow<T>(store: Store, read: (urgent: boolean) => Promise<T>, take: (answer: T | null) => void): () => void {
  let latest = 0, answered = 0, started = 0;
  const again = async (urgent: boolean) => {
    const ticket = ++latest;
    started = Date.now();
    const answer = await read(urgent).catch(() => null);
    if (ticket <= answered) return;
    answered = ticket;
    take(answer);
  };
  void again(false);
  const stop = store.watchView((urgent) => { if (urgent || Date.now() - started >= (answered < latest ? 15_000 : 3000)) void again(urgent); });
  return () => { answered = Infinity; stop(); };
}

export function GoalSourcePicker({ agent, target }: { agent: string; target: TalkTarget }) {
  const { store } = useApp(), tree = store.get("desk");
  useEffect(() => { store.ensure([["desk"]]); }, [store]);
  const files = tree ? [tree.inbox, ...tree.areas.flatMap((area) => area.repos)].flatMap(({ repo, entries }) => entries
    .filter((entry) => entry.kind === "file" && (entry.size ?? 0) <= 16384)
    .map(({ path }) => ({ repo, path }))) : [];
  const { id, source } = target;
  const look = async (file: Address, contents = true) => {
    const [access, read] = await Promise.all([store.source.deskAccess(file), contents ? store.source.deskFile(file.repo, file.path) : null]);
    const version = read?.ok && read.kind === "bytes" && read.etag?.match(/^"([a-f0-9]{40}(?:[a-f0-9]{24})?)"$/)?.[1];
    return { access, read, version, listed: access.ok && access.agents.some((entry) => entry.agent === agent) };
  };
  const readSource = async (file: Address): Promise<GoalSourceResult> => {
    const { access, version, listed } = await look(file);
    return access.ok && version ? { kind: "ready", selection: { goal: id, file, identity: access.file, version }, listed } : { kind: "failed" };
  };
  useEffect(() => {
    if (source?.kind !== "ready") return;
    const { selection } = source;
    let { listed } = source, versionAt = Date.now();
    return follow(store, (urgent) => {
      // Reading a file makes the core fetch its whole repository, so its version is checked once a minute.
      const contents = urgent || Date.now() - versionAt >= 60_000;
      if (contents) versionAt = Date.now();
      return look(selection.file, contents);
    }, (now) => {
      // A read that failed says nothing about the source: the core checks it again when the message is sent.
      if (!now) return;
      const { access, read } = now;
      const lost = (access.ok ? access.file !== selection.identity || (listed && !now.listed) : access.code !== "failed")
        || (read !== null && (read.ok ? now.version !== selection.version : read.status === 404));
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

/** `title` heads the sources where they stand on their own; a goal without any shows neither. */
export function GoalSourceLinks({ goal, lookup, results, title }: { goal: string; lookup?: Lookup; results?: string; title?: string }) {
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
  const rows = links.map((link) => {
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
  });
  return title && links.length ? <Box title={title} testid="goal-sources">{rows}</Box> : <>{rows}</>;
}
