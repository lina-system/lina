import { createContext, type ComponentChildren } from "preact";
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { DeskRepo, DeskTree } from "../../../client/src/api/client";
import { areaKey, deskAncestors, deskNodes, folderKey, kindLabel, repoKey, sizeLabel, type DeskNode, type DeskSort } from "../../../client/src/model/desk";
import { readJson, writeJson } from "../../../client/src/data/storage";
import { href, linkClick, navigate, parse } from "../router";
import { dateClock } from "../../../client/src/time";
import { ReferenceCard } from "../ui/canon/item-actions";
import { FileIcon, FolderIcon } from "../ui/icons";
import { AgentMark, PersonMark, useApp } from "../ui/parts";
import { useViews, ViewRows } from "../views/view-route";
import { FILE_WORDS, SEP, THREAD_WORD, VIEW_WORD, W } from "../../../client/src/words";
import { DeskSearch } from "./desk-search";
import "./desk.css";

const pinsKey = "lina-app:desk-pins";
const Pins = createContext<{ pins: readonly string[]; toggle(key: string): void }>({ pins: [], toggle() {} });
function RecentFiles({ tree, pinned = false }: { tree: DeskTree; pinned?: boolean }) {
  const { pins } = useContext(Pins);
  const recent = useMemo(() => [tree.inbox, ...tree.areas.flatMap((area) => area.repos)]
    .flatMap(({ repo, entries }) => entries.filter((entry) => entry.kind === "file").map((entry) => ({ repo, entry })))
    .filter(row => !pinned || pins.includes(folderKey(row.repo, row.entry.path)))
    .sort((a, b) => b.entry.changed_at - a.entry.changed_at).slice(0, pinned ? undefined : 4), [tree, pinned, pins]);
  if (!recent.length) return null;
  return <section class="desk-recent" aria-label={FILE_WORDS.recent}>
    <h2 class="section-head">{pinned ? W.pinned : FILE_WORDS.recent}</h2>
    <div class="desk-cards">{recent.map(({ repo, entry: { path, changed_at, size } }) => {
      const cut = path.lastIndexOf("/");
      const item = { title: path.slice(cut + 1), source: cut < 0 ? repo : `${repo}/${path.slice(0, cut)}`, firstLine: [dateClock(changed_at), size == null ? null : sizeLabel(size).replace(" ", "\u00a0")].filter(Boolean).join(SEP) };
      return <ReferenceCard key={folderKey(repo, path)} item={item} onOpen={() => navigate({ name: "file", repo, path }, { pick: "desk" })} />;
    })}</div>
  </section>;
}

const columns = ["name", "author", "date", "size", "type"] as const;

function filterNodes(nodes: readonly DeskNode[], type: string, author: string): DeskNode[] {
  return nodes.flatMap<DeskNode>(node => {
    if (node.kind === "file") {
      return (!type || kindLabel(node.path) === type) && (!author || node.entry.changed_by?.name === author) ? [node] : [];
    }
    const children = filterNodes(node.children, type, author);
    return children.length ? [{ ...node, children }] : [];
  });
}

export function DeskScreen() {
  const [pins, setPins] = useState(() => readJson<string[]>("local", pinsKey, []));
  const [filters, setFilters] = useState(false), [type, setType] = useState(""), [author, setAuthor] = useState("");
  const filterCount = [type, author].filter(Boolean).length;
  const pin = (key: string) => {
    const next = pins.includes(key) ? pins.filter(item => item !== key) : [...pins, key];
    writeJson("local", pinsKey, next); setPins(next);
  };
  const [sort, setSort] = useState<DeskSort>({ column: "date", direction: -1 });
  const { store, selected } = useApp(), [open, setOpen] = useState<ReadonlySet<string>>(new Set()), lastRevealedSelection = useRef<string | null>(null);
  useEffect(() => { if (store.status("desk") !== "pending") void store.invalidate([["desk"]]); }, [store]);
  const tree = store.get("desk"), views = useViews();
  useLayoutEffect(() => {
    const route = selected ? parse(selected) : null;
    if (route?.name !== "file") { lastRevealedSelection.current = null; return; }
    if (!tree || lastRevealedSelection.current === selected) return;
    const keys = deskAncestors(tree, route.repo, route.path);
    if (!keys) return;
    lastRevealedSelection.current = selected;
    setOpen((was) => (keys.every((k) => was.has(k)) ? was : new Set([...was, ...keys])));
  }, [tree, selected]);
  if (!tree) return <p class="empty">{store.status("desk") === "pending" ? W.loading : W.readFailed()}</p>;
  const toggle = (key: string) => setOpen((was) => { const n = new Set(was); if (!n.delete(key)) n.add(key); return n; });
  const files = [tree.inbox, ...tree.areas.flatMap(area => area.repos)].flatMap(repo => repo.entries.filter(entry => entry.kind === "file"));
  const select = (label: string, values: (string | null | undefined)[], value: string, change: (next: string) => void) =>
    <label>{label} <select value={value} onChange={e => change(e.currentTarget.value)}><option value="">{THREAD_WORD.all}</option>
      {[...new Set(values)].sort().map(name => name && <option key={name} value={name}>{name}</option>)}
    </select></label>;
  const list = (repo: DeskRepo) => {
    const nodes = deskNodes(repo, sort);
    return { repo: repo.repo, nodes: filterCount ? filterNodes(nodes, type, author) : nodes };
  };
  const inbox = list(tree.inbox);
  const areas = tree.areas.map(({ area, repos }) => ({
    area, own: repos.length === 1 && repos[0].repo === area,
    repos: repos.map(list).filter(r => !filterCount || r.nodes.length),
  })).filter(a => !filterCount || a.repos.length);
  return (
    <Pins.Provider value={{ pins, toggle: pin }}><div class="list desk" data-testid="screen-desk">
      <DeskSearch>
        <button type="button" class="settings-save desk-filter-toggle" data-active={filterCount > 0 || undefined} aria-expanded={filters} onClick={() => setFilters(!filters)}>
          {W.filterFiles}{filterCount ? ` (${filterCount})` : ""}
        </button>
      </DeskSearch>
      {filters && <div class="desk-filter">
        {select(FILE_WORDS.columns.type, files.map(entry => kindLabel(entry.path)), type, setType)}
        {select(FILE_WORDS.columns.author, files.map(entry => entry.changed_by?.name), author, setAuthor)}
      </div>}
      <RecentFiles tree={tree} pinned />
      <RecentFiles tree={tree} />
      <div class="desk-scroll"><div class="desk-table">
      <div class="desk-columns">{columns.map((column) => (
        <button key={column} type="button" aria-pressed={column === sort.column} onClick={() => setSort({ column, direction: column === sort.column && sort.direction === 1 ? -1 : 1 })}>
          {FILE_WORDS.columns[column]}{column === sort.column && (sort.direction === 1 ? " ↑" : " ↓")}
        </button>
      ))}</div>
      <section class="list-section"><h2 class="section-head"><span>{W.deskInbox}</span></h2>{inbox.nodes.length ? <ul class="rows desk-tree"><Nodes {...inbox} depth={0} open={open} toggle={toggle} /></ul> : <p class="empty">{W.empty}</p>}</section>
      {areas.length ? (
        <section class="list-section">
          <h2 class="section-head"><span>{W.deskAreas}</span></h2>
          <ul class="rows desk-tree">
            {areas.map(({ area, repos, own }) => {
              const key = areaKey(area);
              return (
                <Folder key={key} name={area} depth={0} open={open.has(key)} empty={own ? repos[0].nodes.length === 0 : repos.length === 0} onToggle={() => toggle(key)}>
                  {own ? <Nodes {...repos[0]} depth={1} open={open} toggle={toggle} /> : repos.map((r) => <Folder key={repoKey(r.repo)} name={r.repo} depth={1} open={open.has(repoKey(r.repo))} empty={r.nodes.length === 0} onToggle={() => toggle(repoKey(r.repo))}><Nodes {...r} depth={2} open={open} toggle={toggle} /></Folder>)}
                </Folder>
              );
            })}
          </ul>
        </section>
      ) : null}
      </div></div>
      {views?.length ? <section class="list-section" data-testid="desk-views"><h2 class="section-head"><span>{VIEW_WORD.views}</span></h2><ViewRows views={views} desk /></section> : null}
    </div></Pins.Provider>
  );
}

export function Nodes({ repo, nodes, depth, open, toggle }: { repo: string; nodes: readonly DeskNode[]; depth: number; open: ReadonlySet<string>; toggle: (key: string) => void }) {
  return <>{nodes.map((node) => { const key = folderKey(repo, node.path); return node.kind === "folder" ? <Folder key={key} name={node.name} depth={depth} open={open.has(key)} empty={node.children.length === 0} onToggle={() => toggle(key)}><Nodes repo={repo} nodes={node.children} depth={depth + 1} open={open} toggle={toggle} /></Folder> : <File key={key} repo={repo} node={node} depth={depth} />; })}</>;
}

const Folder = ({ name, depth, open, empty, onToggle, children }: { name: string; depth: number; open: boolean; empty?: boolean; onToggle: () => void; children: ComponentChildren }) => (
  <li><button type="button" class="desk-row" style={{ "--depth": depth }} aria-expanded={open} onClick={onToggle}><FolderIcon /><span class="desk-name">{name}</span></button>{open ? <ul>{empty ? <li><p class="empty">{W.empty}</p></li> : children}</ul> : null}</li>
);

function Author({ by }: { by: NonNullable<Extract<DeskNode, { kind: "file" }>["entry"]["changed_by"]> }) {
  const agent = useApp().model.agents.find((a) => by.kind === "agent" && a.name === by.name);
  return <span class="desk-author">{by.kind === "person" ? <PersonMark /> : agent ? <AgentMark id={agent.id} /> : null}<span class="one-line">{by.name}</span></span>;
}

function File({ repo, node, depth }: { repo: string; node: Extract<DeskNode, { kind: "file" }>; depth: number }) {
  const { selected } = useApp(), to = href({ name: "file", repo, path: node.path });
  const { changed_at, changed_by, size } = node.entry;
  const { pins, toggle } = useContext(Pins), key = folderKey(repo, node.path), pinned = pins.includes(key);
  return <li class="desk-file-row"><button type="button" class="desk-pin" aria-label={`${node.name} ${W.pinned}`} aria-pressed={pinned} onClick={() => toggle(key)}>{pinned ? "★" : "☆"}</button><a href={to} class="desk-row desk-entry" style={{ "--depth": depth }} aria-label={node.name} aria-current={selected === to ? "page" : undefined} onClick={e => linkClick(e, "desk")}>
    <span class="desk-name"><FileIcon /><span>{node.name}</span></span>
    <span>{changed_by ? <Author by={changed_by} /> : null}</span>
    <time dateTime={new Date(changed_at * 1000).toISOString()}>{dateClock(changed_at)}</time>
    <span>{size != null && sizeLabel(size)}</span>
    <span>{kindLabel(node.name)}</span>
  </a></li>;
}
