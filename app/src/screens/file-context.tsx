import { useEffect, useState } from "preact/hooks";
import { conversationItems } from "../api/client";
import type { Address, Lookup } from "../data/desk-versions";
import { WORK_ONLY } from "../mode";
import { todoTitle } from "../model/todos";
import { href, linkClick, navigate } from "../router";
import { useApp } from "../ui/parts";
import { hiddenSources, sourceFiles, type ViewRead } from "../views/view-model";
import { useViews } from "../views/view-route";
import { FILE_VERSION_WORD, FILE_WORDS as F, SEP, VIEW_WORD, W } from "../words";
import { GoalSourceLinks } from "./goal-sources";
import "./file-context.css";

export function FileContext({ lookup, marked }: { lookup: Lookup; marked: boolean }) {
  const { store } = useApp(), views = useViews();
  useEffect(() => {
    const ids = [...lookup.goals, ...lookup.tasks].filter((id) => !store.item(id));
    if (ids.length) store.ensure(ids.map((id) => ["item", id]));
  }, [store, lookup]);
  if (store.denied) return null;
  const { repo, path } = lookup, artifacts = lookup.artifacts.filter((a) => a.commit);
  const brain = store.get("desk")?.brain?.repo;
  const mixed = artifacts.some((a) => a.kind !== artifacts[0].kind);
  return (
    <div class="file-context" data-testid="file-context">
      {lookup.goals.map((id) => <GoalLinks key={id} id={id} lookup={lookup} />)}
      {artifacts.map((a) => {
        const task = store.item(a.task), run = task?.kind === "task" && task.task.runs.find((r) => r.run === a.run);
        const name = path.slice(a.goal.length + 1);
        if (a.repo !== repo || a.path !== path || !path.startsWith(`${a.goal}/`)) return null;
        return <div key={a.run} class="file-link"><span>{marked && !mixed ? W.runs : FILE_VERSION_WORD[a.kind]}</span>
          <a href={href({ name: "result", run: a.run, path: name })} onClick={linkClick}>{[task?.title, run ? F.run(run.attempt) : name].filter(Boolean).join(SEP)}</a>
        </div>;
      })}
      {brain && brain !== repo ? <Citations repo={repo} path={path} brain={brain} /> : null}
      {views?.map(({ id }) => <UsingView key={id} id={id} repo={repo} path={path} />)}
    </div>
  );
}

function usesFile(view: ViewRead, repo: string, path: string) {
  const hidden = hiddenSources(view.definition);
  return sourceFiles(view.definition).some(({ source, item, file }) => {
    if (file.repo !== repo || file.path !== path || hidden.has(source)) return false;
    const data = view.sources[source];
    if (data?.state !== "ok" || !view.can.sources[source]?.includes("read")) return false;
    return item === null ? Boolean(data.version) : data.files?.some((f) => f.id === item && f.repo === repo && f.path === path && f.version !== null);
  });
}

function UsingView({ id, repo, path }: Address & { id: string }) {
  const { store } = useApp(), [title, setTitle] = useState("");
  const read = async () => {
    const result = await store.source.openView(id).catch(() => null);
    return result?.ok && result.view.definition.id === id && usesFile(result.view, repo, path) ? result.view.definition.title : "";
  };
  useEffect(() => {
    let live = true;
    void read().then((name) => { if (live) setTitle(name); });
    return () => { live = false; };
  }, [store, id, repo, path]);
  if (!title) return null;
  const route = { name: "view", id } as const;
  return <div class="file-link"><span>{VIEW_WORD.view}</span><a href={href(route)} onClick={async (event) => {
    event.preventDefault();
    const link = event.currentTarget;
    const current = await read();
    if (!link.isConnected || store.denied) return;
    if (current) navigate(route);
    else setTitle("");
  }}>{title}</a></div>;
}

function GoalLinks({ id, lookup }: { id: string; lookup: Lookup }) {
  const { store } = useApp(), goal = store.item(id), conversation = goal?.conversation_id;
  useEffect(() => {
    if (conversation) store.ensure([["items", conversationItems(conversation)]]);
  }, [store, conversation]);
  const tasks = lookup.tasks.filter((task) => lookup.artifacts.some((a) => a.goal === id && a.task === task));
  const rows = conversation ? store.get("items", conversationItems(conversation))?.items : undefined;
  const todos = (rows ?? store.listed()).filter((row) => row.kind === "todo" && row.goal_id === id && (!row.task_id || tasks.includes(row.task_id)));
  return <>
    <GoalSourceLinks goal={id} lookup={lookup} />
    {goal ? <div class="file-link"><span>{W.goals}</span><a href={href({ name: "goal", id })} onClick={linkClick}>{goal.title}</a></div> : null}
    {todos.map((todo) => <div key={todo.id} class="file-link"><span>{W.todo}</span><a href={href({ name: "item", id: todo.id })} onClick={linkClick}>{todoTitle(todo, goal?.title)}</a></div>)}
    {tasks.map((task) => {
      const item = store.item(task);
      return item ? <div key={task} class="file-link"><span>{W.cards}</span><a href={href({ name: "item", id: task })} onClick={linkClick}>{item.title}</a></div> : null;
    })}
  </>;
}

function Citations({ repo, path, brain }: Address & { brain: string }) {
  const { store } = useApp(), [pages, setPages] = useState<string[] | null>([]);
  const reference = `${repo}/${path}`;
  useEffect(() => {
    const abort = new AbortController();
    void store.source.deskSearch(reference, abort.signal).then(async (result) => {
      if (abort.signal.aborted) return;
      if (result.kind === "failed" && result.denied) store.credentialRefused();
      if (result.kind !== "data") return setPages(null);
      const literal = reference.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const cite = new RegExp(`(?:^|[\\s\u0060'"(<\\[])${literal}(?=$|[\\s\u0060'")>\\],;]|\\.(?:\\s|$))`, "m");
      const matches = new Set<string>(), clipped = new Set<string>();
      for (const hit of result.data.hits) {
        if (hit.repo !== brain || !hit.text) continue;
        if (Array.from(hit.text).length === 200) clipped.add(hit.path);
        else if (cite.test(hit.text)) matches.add(hit.path);
      }
      for (const page of clipped) {
        if (abort.signal.aborted) return;
        if (matches.has(page)) continue;
        const file = await store.source.deskFile(brain, page);
        if (abort.signal.aborted) return;
        if (!file.ok) {
          if (file.status === 401 || file.status === 403) return store.credentialRefused();
          continue;
        }
        if (file.kind === "bytes" && cite.test(await file.blob.text())) matches.add(page);
      }
      if (!abort.signal.aborted) setPages([...matches]);
    });
    return () => abort.abort();
  }, [store, reference, brain]);
  if (!pages) return <p class="sub" role="status">{W.readFailed(F.brain)}</p>;
  return <>{pages.map((page) => <div key={page} class="file-link"><span>{F.brain}</span><a href={href({ name: "file", repo: brain, path: page })} onClick={linkClick}>{page}</a></div>)}</>;
}

export function ResultSource({ run, path }: { run: string; path: string }) {
  const { store } = useApp(), [source, setSource] = useState<{ goal: string; lookup: Lookup } | null>(null);
  const tree = store.get("desk");
  useEffect(() => { if (!WORK_ONLY) store.ensure([["desk"]]); }, [store]);
  useEffect(() => {
    if (WORK_ONLY || !tree) return;
    const abort = new AbortController();
    const task = store.listed().find((row) => row.kind === "task" && row.task.runs.some((r) => r.run === run));
    const repos = [tree.inbox, ...tree.areas.flatMap((area) => area.repos)];
    const candidates = repos.flatMap(({ repo, entries }) => entries.flatMap((entry) => {
      const goal = task?.goal_id ?? entry.path.split("/", 1)[0];
      return entry.kind === "file" && entry.path === `${goal}/${path}` ? [{ repo, path: entry.path }] : [];
    }));
    async function resolve() {
      for (const candidate of candidates) {
        const result = await store.source.deskLookup(candidate.repo, candidate.path, abort.signal);
        if (abort.signal.aborted) return;
        if (result.kind === "failed" && result.denied) return store.credentialRefused();
        if (result.kind !== "data" || result.data.repo !== candidate.repo || result.data.path !== candidate.path) continue;
        const found = result.data.artifacts.find((a) => a.repo === candidate.repo && a.path === candidate.path && a.commit && a.run === run && a.path === `${a.goal}/${path}`);
        if (found) return setSource({ goal: found.goal, lookup: { ...result.data, artifacts: [found] } });
      }
    }
    setSource(null);
    void resolve();
    return () => abort.abort();
  }, [store, tree, run, path]);
  if (!source || store.denied) return null;
  const { repo, path: file } = source.lookup;
  return <>
    <div class="file-context file-link"><span>{F.source}</span><a href={href({ name: "file", repo, path: file })} onClick={linkClick}>{repo}/{file}</a></div>
    <GoalSourceLinks goal={source.goal} lookup={source.lookup} />
  </>;
}
