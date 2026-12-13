import { useEffect, useState } from "preact/hooks";
import type { Address, Lookup } from "../data/desk-versions";
import type { GoalSources } from "../data/source";
import { href, linkClick } from "../router";
import { useApp } from "../ui/parts";
import { setTalkTarget, talkTarget, type TalkTarget } from "../ui/talk-target";
import { SEP, W } from "../words";

const address = (file: Address) => `${file.repo}/${file.path}`;

export function GoalSourcePicker({ agent, target }: { agent: string; target: TalkTarget }) {
  const { store } = useApp(), tree = store.get("desk");
  useEffect(() => { store.ensure([["desk"]]); }, [store]);
  const files = tree ? [tree.inbox, ...tree.areas.flatMap((area) => area.repos)].flatMap(({ repo, entries }) => entries
    .filter((entry) => entry.kind === "file" && (entry.size ?? 0) <= 16384)
    .map(({ path }) => ({ repo, path }))) : [];
  const { id, source } = target;
  const choose = async (file?: Address) => {
    const pending: TalkTarget = { kind: "goal", id, source: { kind: "reading" } };
    setTalkTarget(store, agent, file ? pending : { kind: "goal", id });
    if (!file) return;
    const [access, read] = await Promise.all([store.source.deskAccess(file), store.source.deskFile(file.repo, file.path)]);
    if (talkTarget(store, agent) !== pending) return;
    const version = read.ok && read.kind === "bytes" && read.etag?.match(/^"([a-f0-9]{40}(?:[a-f0-9]{24})?)"$/)?.[1];
    setTalkTarget(store, agent, { kind: "goal", id, source: access.ok && version
      ? { kind: "ready", selection: { goal: id, file, identity: access.file, version } }
      : { kind: "failed" } });
  };
  if (source) return <button type="button" class="text-button one-line" aria-label={W.sourceClear} onClick={() => void choose()}>
    {source.kind === "ready" ? address(source.selection.file) : source.kind === "reading" ? W.sourceLoading : W.sourceFailed} ×
  </button>;
  return files.length ? <select class="goal-source-picker" aria-label={W.sourcePick} value="" onChange={(event) => void choose(files.find((file) => address(file) === event.currentTarget.value))}>
    <option value="">{W.sourcePick}</option>
    {files.map((file) => <option key={address(file)} value={address(file)}>{address(file)}</option>)}
  </select> : null;
}

type Link = GoalSources["sources"][number];
const evidence = { attached: W.sourceAttached, sent: W.sourceSent, cited: W.sourceCited };

function Preview({ goal, link }: { goal: string; link: Link }) {
  const { store } = useApp(), [text, setText] = useState<string | null>(null);
  const open = async () => {
    if (text !== null) return setText(null);
    const result = await store.source.goalSources(goal, link.instruction);
    const current = result.kind === "data" && result.data.goal === goal && result.data.sources.find((row) => row.instruction === link.instruction);
    if (!current || !current.origin || current.origin.commit !== link.origin?.commit || current.origin.version !== link.origin.version) return setText(W.sourceHidden);
    setText(current.text ?? W.sourceHidden);
  };
  useEffect(() => {
    const hide = () => setText(null);
    window.addEventListener("blur", hide);
    return () => window.removeEventListener("blur", hide);
  }, []);
  if (!link.origin || text === W.sourceHidden) return <span class="sub">{W.sourceHidden}</span>;
  return <>
    <button type="button" class="text-button wrap-line" onClick={open} aria-expanded={text !== null}>{W.sourceOpen}{SEP}{link.origin.version.slice(0, 8)}</button>
    {text !== null && <pre class="desk-text">{text}</pre>}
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
