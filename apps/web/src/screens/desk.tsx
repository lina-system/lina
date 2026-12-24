import { createContext, type ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { DeskRepo, DeskTree } from "../../../client/src/api/client";
import { areaKey, DESK_WORD, deskAncestors, deskNodes, deskPlace, folderKey, holdsLabel, kindLabel, previewOf, repoKey, sizeLabel, type DeskNode, type DeskSort, type Preview } from "../../../client/src/model/desk";
import { readJson, readStorage, writeJson } from "../../../client/src/data/storage";
import { href, isFrame, linkClick, navigate, parse } from "../router";
import { dateClock } from "../../../client/src/time";
import { ReferenceCard } from "../ui/canon/item-actions";
import { ChevronIcon, FileIcon, FolderIcon, FunnelIcon, SearchIcon } from "../ui/icons";
import { AgentMark, PersonMark, useApp } from "../ui/parts";
import { useViews, ViewRows } from "../views/view-route";
import { FILE_VERSION_WORD, FILE_WORDS, SEP, THREAD_WORD, VIEW_WORD, W } from "../../../client/src/words";
import { DeskSelect } from "./desk-filter";
import { DeskFailure } from "./desk-media";
import { DownIcon, FileTextIcon, OpenFolderIcon, SortIcon, StarIcon, UpIcon, UploadIcon } from "./desk-icons";
import { DeskSearch } from "./desk-search";
import "./desk.css";

const pinsKey = "lina-app:desk-pins";
const readPins = (): string[] => { const saved = readJson<unknown>("local", pinsKey, []); return Array.isArray(saved) ? saved.filter((key) => typeof key === "string") : []; };
export const forgetPins = () => writeJson("local", pinsKey, null);
/** One step of the way to a folder; the group a folder stands in has no key. */
type Step = { readonly key?: string; readonly name: string };
type Toggle = (key: string, trail: readonly Step[]) => void;
/** `tree` draws rows as the column beside an open file does: a name alone. `at` is the folder the trail ends on. */
const List = createContext<{ pins: readonly string[]; toggle(key: string): void; wide: boolean; tree: boolean; at?: string }>({ pins: [], toggle() {}, wide: false, tree: false });

function RecentFiles({ tree, pinned = false }: { tree: DeskTree; pinned?: boolean }) {
  const { pins } = useContext(List), { wide } = useApp();
  const recent = useMemo(() => [tree.inbox, ...tree.areas.flatMap((area) => area.repos)]
    .flatMap(({ repo, entries }) => entries.filter((entry) => entry.kind === "file").map((entry) => ({ repo, entry })))
    .filter(row => !pinned || pins.includes(folderKey(row.repo, row.entry.path)))
    .sort((a, b) => b.entry.changed_at - a.entry.changed_at).slice(0, pinned ? undefined : 4), [tree, pinned, pins]);
  if (!recent.length) return null;
  const title = pinned ? W.pinned : FILE_WORDS.recent;
  return <section class="desk-recent" aria-label={title}>
    <h2 class="section-head">{title}{wide && <> <span class="desk-count">{recent.length}</span></>}</h2>
    <div class="desk-cards">{recent.map(({ repo, entry: { path, changed_at, size } }) => {
      const cut = path.lastIndexOf("/"), name = path.slice(cut + 1), open = () => navigate({ name: "file", repo, path }, { pick: "desk" });
      const bytes = size == null ? null : sizeLabel(size).replace(" ", "\u00a0");
      if (wide) return <FileCard key={folderKey(repo, path)} name={name} line={[bytes?.replace("\u00a0", ""), deskPlace(tree, repo, path).join("/"), dateClock(changed_at)].filter(Boolean).join(SEP)} onOpen={open} />;
      const item = { title: name, source: cut < 0 ? repo : `${repo}/${path.slice(0, cut)}`, firstLine: [dateClock(changed_at), bytes].filter(Boolean).join(SEP) };
      return <ReferenceCard key={folderKey(repo, path)} item={item} onOpen={open} />;
    })}</div>
  </section>;
}

/** The page a card shows: its kind's shapes, never the file's own text. */
function Art({ kind }: { kind: Preview | null }) {
  return <svg width="200" height="140" viewBox="0 0 200 140" focusable="false">
    <rect class="paper" width="200" height="150" rx="6" />
    {kind === "sheet" ? [0, 1, 2, 3, 4, 5].flatMap((row) => [0, 1, 2, 3].map((col) => <rect key={`${row}-${col}`} class={row ? undefined : "ink"} x={12 + col * 46} y={14 + row * 20} width="40" height="14" rx="2" />))
      : kind === "image" || kind === "video" ? <><path class="ink" d="M14 126 70 64l38 38 28-26 50 50Z" /><circle class="ink" cx="150" cy="38" r="14" /></>
      : <><rect class="ink" x="16" y="18" width="110" height="10" rx="3" />{[168, 120, 168, 168, 120].map((width, i) => <rect key={i} x="16" y={36 + i * 18} width={width} height="7" rx="3" />)}</>}
  </svg>;
}

/** The picture shows the kind of file, which its mark names, so the title leaves the extension to it. */
function FileCard({ name, line, onOpen }: { name: string; line: string; onOpen: () => void }) {
  const kind = kindLabel(name), stem = kind ? name.slice(0, -kind.length - 1) : name, preview = kind === "CSV" ? "sheet" : previewOf(name);
  return <button type="button" class="desk-card" onClick={onOpen}>
    <span class="desk-art" data-kind={preview ?? undefined} aria-hidden="true">{kind && <b>{kind}</b>}<Art kind={preview} /></span>
    <strong>{stem}{kind && <span class="visually-hidden">{name.slice(stem.length)}</span>}</strong>{" "}
    <small>{line}</small>
  </button>;
}

/** Puts a chosen file in the inbox. The core makes the file only where none of that name stands. */
function Upload({ repo }: { repo: string }) {
  const { store } = useApp(), api = store.source.deskVersions, [busy, setBusy] = useState(false), [error, setError] = useState("");
  if (!api) return null;
  const send = async (file: File) => {
    setBusy(true); setError("");
    // macOS hands over a Korean name in separate letters, which would pass for another name.
    const result = await store.write(() => api.save({ repo, path: file.name.normalize("NFC") }, file, { kind: "create" }), { refresh: false });
    if (!result.ok) setError(result.status === 412 || result.status === 409 ? DESK_WORD.exists : result.status === 401 || result.status === 403 ? FILE_VERSION_WORD.denied : W.saveFailed);
    if (result.ok || result.status === 0) await store.invalidate([["desk"]]);
    setBusy(false);
  };
  return <>
    <label class="desk-upload" aria-busy={busy}><UploadIcon />{DESK_WORD.upload}<input type="file" disabled={busy} onChange={(event) => {
      const file = event.currentTarget.files?.[0];
      event.currentTarget.value = "";
      if (file) void send(file);
    }} /></label>
    {error && <p class="desk-upload-error" role="alert">{error}</p>}
  </>;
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

type Held = { readonly repo: string; readonly nodes: readonly DeskNode[] };
/** The files left by a filter, under the folder each stands in: `place` by the names shown, `folder` by its path on disk. */
function placesOf({ repo, nodes }: Held, place: string, folder = ""): { place: string; repo: string; folder: string; files: DeskNode[] }[] {
  const files = nodes.filter((node) => node.kind === "file");
  return [...(files.length ? [{ place, repo, folder, files }] : []), ...nodes.flatMap((node) => node.kind === "folder" ? placesOf({ repo, nodes: node.children }, `${place}/${node.name}`, node.path) : [])];
}

const INBOX = "group:inbox", AREAS = "group:areas";

/** The list keeps its reading position while a file is open beside the column that stands in for it. */
function useListPlace(beside: boolean, ready: boolean) {
  const root = useRef<HTMLDivElement>(null), place = useRef(0), was = useRef(beside);
  useLayoutEffect(() => {
    const pane = root.current?.closest<HTMLElement>(".list-pane"), opened = beside && !was.current, closed = !beside && was.current;
    was.current = beside;
    if (!pane) return;
    if (beside) {
      if (!opened) return;
      pane.scrollTop = 0;
      if (document.activeElement === document.body) pane.querySelector<HTMLElement>("[aria-current=page]")?.focus({ preventScroll: true });
      return;
    }
    const restore = () => { pane.scrollTop = place.current; }, keep = () => { place.current = pane.scrollTop; };
    // Closing a file scrolls the pane to where the column stood and then focuses the file's row. A press focuses too, on a row the reader can see.
    const settle = () => pane.removeEventListener("focusin", restore);
    restore();
    if (closed) pane.addEventListener("focusin", restore, { once: true });
    pane.addEventListener("pointerdown", settle);
    pane.addEventListener("scroll", keep);
    return () => { settle(); pane.removeEventListener("pointerdown", settle); pane.removeEventListener("scroll", keep); };
  }, [beside, ready]);
  return root;
}

export function DeskScreen() {
  const [pins, setPins] = useState(readPins);
  // Another window may pin or unpin meanwhile; without its change the next press here would undo it.
  useEffect(() => {
    const follow = (e: StorageEvent) => { if (e.key === pinsKey || e.key === null) setPins(readPins()); };
    window.addEventListener("storage", follow);
    return () => window.removeEventListener("storage", follow);
  }, []);
  const [filters, setFilters] = useState(false), [type, setType] = useState(""), [author, setAuthor] = useState("");
  const filterCount = [type, author].filter(Boolean).length;
  const pin = (key: string) => {
    // The saved list may be newer than this window's; without one, as in a browser that keeps nothing, this window's counts.
    const others = (readStorage(pinsKey) === null ? pins : readPins()).filter(item => item !== key);
    const next = pins.includes(key) ? others : [...others, key];
    writeJson("local", pinsKey, next); setPins(next);
  };
  const [sort, setSort] = useState<DeskSort>({ column: "date", direction: -1 });
  const [trail, setTrail] = useState<readonly Step[]>([]), [finding, setFinding] = useState(false), [tools, setTools] = useState<Element | null>(null);
  const { store, selected, wide } = useApp(), [open, setOpen] = useState<ReadonlySet<string>>(new Set([INBOX, AREAS])), lastRevealedSelection = useRef<string | null>(null);
  const beside = wide && isFrame(parse(window.location.hash || "#/"));
  useEffect(() => { if (store.status("desk") !== "pending") void store.invalidate([["desk"]]); }, [store]);
  const tree = store.get("desk"), views = useViews(), root = useListPlace(beside, Boolean(tree));
  useLayoutEffect(() => { setTools(beside ? document.querySelector(".toolbar-tools") : null); if (!beside) setFinding(false); }, [beside]);
  useLayoutEffect(() => {
    const route = selected ? parse(selected) : null;
    if (route?.name !== "file") { lastRevealedSelection.current = null; return; }
    if (!tree || lastRevealedSelection.current === selected) return;
    const keys = deskAncestors(tree, route.repo, route.path);
    if (!keys) return;
    lastRevealedSelection.current = selected;
    setOpen((was) => (keys.every((k) => was.has(k)) ? was : new Set([...was, ...keys])));
  }, [tree, selected]);
  if (!tree) {
    const status = store.status("desk");
    const line = status !== "failed" && status !== "missing" ? <p class="empty" role="status">{W.loading}</p>
      : <DeskFailure message={store.offline ? W.offline : W.readFailed()} retry={() => void store.invalidate([["desk"]])} />;
    // A window keeps the Desk's own frame, so nothing moves when the files arrive.
    return wide ? <div class="list desk">{line}</div> : line;
  }
  const toggle: Toggle = (key, steps) => {
    const closing = open.has(key), at = trail.findIndex((step) => step.key === key);
    setOpen((was) => { const n = new Set(was); if (!n.delete(key)) n.add(key); return n; });
    if (!closing) setTrail(steps);
    else if (at >= 0) setTrail(trail.slice(0, at));
  };
  const files = [tree.inbox, ...tree.areas.flatMap(area => area.repos)].flatMap(repo => repo.entries.filter(entry => entry.kind === "file"));
  const select = (label: string, values: (string | null | undefined)[], value: string, change: (next: string) => void) => {
    const names = [...new Set(values)].filter((name) => name != null && name !== "").sort() as string[];
    if (wide) return <DeskSelect label={label} value={value} options={names} onChange={change} />;
    return <label>{label} <select value={value} onChange={e => change(e.currentTarget.value)}><option value="">{THREAD_WORD.all}</option>
      {names.map(name => <option key={name} value={name}>{name}</option>)}
    </select></label>;
  };
  const list = (repo: DeskRepo): Held => {
    const nodes = deskNodes(repo, sort);
    return { repo: repo.repo, nodes: filterCount ? filterNodes(nodes, type, author) : nodes };
  };
  const inbox = list(tree.inbox);
  const areas = tree.areas.map(({ area, repos }) => ({
    area, own: repos.length === 1 && repos[0].repo === area,
    repos: repos.map(list).filter(r => !filterCount || r.nodes.length),
  })).filter(a => !filterCount || a.repos.length);
  const inInbox: Step = { name: W.deskInbox }, inAreas: Step = { name: W.deskAreas };
  const areaRows = (depth: number) => areas.map(({ area, repos, own }) => {
    const key = areaKey(area), steps = [inAreas, { key, name: area }];
    return (
      <Folder key={key} id={key} name={area} depth={depth} open={open.has(key)} note={own ? holdsLabel(repos[0].nodes) : repos.length ? DESK_WORD.folders(repos.length) : DESK_WORD.empty} empty={own ? repos[0].nodes.length === 0 : repos.length === 0} onToggle={() => toggle(key, steps)}>
        {own ? <Nodes {...repos[0]} depth={depth + 1} open={open} toggle={toggle} trail={steps} /> : repos.map((r) => {
          const inner = repoKey(r.repo), to = [...steps, { key: inner, name: r.repo }];
          return <Folder key={inner} id={inner} name={r.repo} depth={depth + 1} open={open.has(inner)} note={holdsLabel(r.nodes)} empty={r.nodes.length === 0} onToggle={() => toggle(inner, to)}><Nodes {...r} depth={depth + 2} open={open} toggle={toggle} trail={to} /></Folder>;
        })}
      </Folder>
    );
  });
  const inboxRows = (depth: number) => <Nodes {...inbox} depth={depth} open={open} toggle={toggle} trail={[inInbox]} />;
  const inside = wide && !beside && !filterCount && trail.length > 1;
  const filterButton = (body: ComponentChildren, name: string) =>
    <button type="button" class={`desk-filter-toggle ${name}`} aria-label={beside ? W.filterFiles : undefined} data-active={filterCount > 0 || undefined} aria-expanded={filters} onClick={() => setFilters(!filters)}>{body}</button>;
  const filterRow = filters && <div class="desk-filter">
    {select(FILE_WORDS.columns.type, files.map(entry => kindLabel(entry.path)), type, setType)}
    {select(FILE_WORDS.columns.author, files.map(entry => entry.changed_by?.name), author, setAuthor)}
    {wide && filterCount > 0 && <button type="button" class="text-button" onClick={() => { setType(""); setAuthor(""); }}>{DESK_WORD.clear}</button>}
  </div>;
  const group = (title: string, rows: ComponentChildren, some: boolean) =>
    <section class="list-section"><h2 class="section-head"><span>{title}</span></h2>{some ? <ul class="rows desk-tree">{rows}</ul> : <p class="empty">{W.empty}</p>}</section>;
  const places = wide && filterCount ? [...placesOf(inbox, W.deskInbox), ...areas.flatMap((a) => a.repos.flatMap((r) => placesOf(r, r.repo)))] : null;
  // Two goals may carry one title; their folders on disk then tell the headings apart.
  const shared = (place: string) => places!.filter((each) => each.place === place).length > 1;
  return (
    <List.Provider value={{ pins, toggle: pin, wide, tree: beside, at: inside ? trail[trail.length - 1].key : undefined }}><div class="list desk" ref={root} data-testid="screen-desk">
      <DeskSearch folded={beside && !finding} focused={beside && finding}>
        {!beside && filterButton(<>{W.filterFiles}{filterCount ? wide ? <> <span class="desk-filter-count">{filterCount}</span></> : ` (${filterCount})` : null}{wide && <ChevronIcon />}</>, "settings-save")}
        {wide && !beside && <Upload repo={tree.inbox.repo} />}
      </DeskSearch>
      {filterRow}
      {beside ? <>
        {tools && createPortal(<>
          <button type="button" class="tool" aria-label={FILE_WORDS.search} aria-expanded={finding} onClick={() => setFinding(!finding)}><SearchIcon /></button>
          {filterButton(<FunnelIcon />, "tool")}
        </>, tools)}
        <section class="desk-files" aria-label={FILE_WORDS.columns.name}>
          <h2>{FILE_WORDS.columns.name}</h2>
          <ul>
            <Folder id={INBOX} name={W.deskInbox} depth={0} open={open.has(INBOX)} empty={!inbox.nodes.length} onToggle={() => toggle(INBOX, trail)}>{inboxRows(1)}</Folder>
            {areas.length ? <Folder id={AREAS} name={W.deskAreas} depth={0} open={open.has(AREAS)} onToggle={() => toggle(AREAS, trail)}>{areaRows(1)}</Folder> : null}
          </ul>
        </section>
      </> : <>
        {inside ? <nav class="desk-trail" aria-label={FILE_WORDS.columns.name}><OpenFolderIcon /><button type="button" onClick={() => setTrail([])}>{W.desk}</button>{trail.map((step, i) => <span key={step.key ?? step.name}><ChevronIcon />
          {i === trail.length - 1 ? <b aria-current="location">{step.name}</b> : step.key ? <button type="button" onClick={() => setTrail(trail.slice(0, i + 1))}>{step.name}</button> : step.name}</span>)}</nav>
          : <><RecentFiles tree={tree} pinned /><RecentFiles tree={tree} /></>}
        <div class="desk-scroll"><div class="desk-table">
          <div class="desk-columns">{columns.map((column) => (
            <button key={column} type="button" aria-pressed={column === sort.column} onClick={() => setSort({ column, direction: column === sort.column && sort.direction === 1 ? -1 : 1 })}>
              {FILE_WORDS.columns[column]}{wide ? column !== sort.column ? <SortIcon /> : sort.direction === 1 ? <UpIcon /> : <DownIcon /> : column === sort.column && (sort.direction === 1 ? " ↑" : " ↓")}
            </button>
          ))}</div>
          {places ? (places.length ? places.map(({ place, repo, folder, files: found }) => <div key={folderKey(repo, folder)}>{group([place, shared(place) && folder, type ? DESK_WORD.kinds(type, found.length) : DESK_WORD.files(found.length)].filter(Boolean).join(SEP), <Nodes repo={repo} nodes={found} depth={0} open={open} toggle={toggle} />, true)}</div>) : <p class="empty" role="status">{W.searchNone}</p>) : <>
            {group(W.deskInbox, inboxRows(0), inbox.nodes.length > 0)}
            {areas.length ? group(W.deskAreas, areaRows(0), true) : null}
          </>}
        </div></div>
      </>}
      {views?.length && !places ? <section class="list-section" data-testid="desk-views"><h2 class="section-head"><span>{VIEW_WORD.views}</span></h2><ViewRows views={views} desk /></section> : null}
    </div></List.Provider>
  );
}

export function Nodes({ repo, nodes, depth, open, toggle, trail = [] }: { repo: string; nodes: readonly DeskNode[]; depth: number; open: ReadonlySet<string>; toggle: Toggle; trail?: readonly Step[] }) {
  return <>{nodes.map((node) => {
    const key = folderKey(repo, node.path);
    if (node.kind === "file") return <File key={key} repo={repo} node={node} depth={depth} />;
    // A goal's folder stands under the goal's title, so its row also gives the name it has on disk.
    const steps = [...trail, { key, name: node.name }], own = node.path.slice(node.path.lastIndexOf("/") + 1);
    return <Folder key={key} id={key} name={node.name} depth={depth} open={open.has(key)} note={[own !== node.name && own, holdsLabel(node.children)].filter(Boolean).join(SEP)} empty={node.children.length === 0} onToggle={() => toggle(key, steps)}><Nodes repo={repo} nodes={node.children} depth={depth + 1} open={open} toggle={toggle} trail={steps} /></Folder>;
  })}</>;
}

function Folder({ id, name, depth, open, note, empty, onToggle, children }: { id: string; name: string; depth: number; open: boolean; note?: string; empty?: boolean; onToggle: () => void; children: ComponentChildren }) {
  const { wide, tree, at } = useContext(List), Mark = wide && open ? OpenFolderIcon : FolderIcon;
  return <li><button type="button" class="desk-row" style={{ "--depth": depth }} aria-label={name} aria-description={tree ? undefined : note} aria-expanded={open} aria-current={at === id ? "true" : undefined} onClick={onToggle}>
    {tree && <ChevronIcon />}<span class="desk-name"><Mark /><span>{name}</span></span>{!tree && note && <span class="desk-holds">{note}</span>}
  </button>{open ? <ul>{empty ? <li><p class="empty">{W.empty}</p></li> : children}</ul> : null}</li>;
}

export function Author({ by }: { by: NonNullable<Extract<DeskNode, { kind: "file" }>["entry"]["changed_by"]> }) {
  const agent = useApp().model.agents.find((a) => by.kind === "agent" && a.name === by.name);
  return <span class="desk-author">{by.kind === "person" ? <PersonMark /> : agent ? <AgentMark id={agent.id} /> : null}<span class="one-line">{by.name}</span></span>;
}

function File({ repo, node, depth }: { repo: string; node: Extract<DeskNode, { kind: "file" }>; depth: number }) {
  const { selected } = useApp(), to = href({ name: "file", repo, path: node.path });
  const { changed_at, changed_by, size } = node.entry;
  const { pins, toggle, wide, tree } = useContext(List), key = folderKey(repo, node.path), pinned = pins.includes(key);
  const link = { href: to, style: { "--depth": depth }, "aria-label": node.name, "aria-current": selected?.split("?")[0] === to ? "page" as const : undefined, onClick: (e: MouseEvent) => linkClick(e, "desk") };
  if (tree) return <li><a {...link} class="desk-row"><span class="desk-name"><FileTextIcon /><span>{node.name}</span></span></a></li>;
  return <li class="desk-file-row"><button type="button" class="desk-pin" aria-label={`${node.name} ${W.pinned}`} aria-pressed={pinned} onClick={() => toggle(key)}>{wide ? <StarIcon /> : pinned ? "★" : "☆"}</button><a {...link} class="desk-row desk-entry">
    <span class="desk-name">{wide ? <FileTextIcon /> : <FileIcon />}<span>{node.name}</span></span>
    <span>{changed_by ? <Author by={changed_by} /> : null}</span>
    <time dateTime={new Date(changed_at * 1000).toISOString()}>{dateClock(changed_at)}</time>
    <span>{size != null && sizeLabel(size)}</span>
    <span>{kindLabel(node.name)}</span>
  </a></li>;
}
