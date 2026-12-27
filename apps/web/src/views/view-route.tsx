// A view opened from the Desk, a card or a goal: always by its id, so a moved folder or a new definition opens the same view.
import { useEffect, useMemo, useState } from "preact/hooks";
import type { Store } from "../../../client/src/data/store";
import { href, linkClick } from "../router";
import { FrameClose } from "../screens/details";
import { agentName, Box, useApp } from "../ui/parts";
import { PanelIcon } from "../ui/icons";
import type { Agent } from "./view-sharing";
import { SEP, VIEW_WORD, W } from "../../../client/src/words";
import { dateLabel } from "../../../client/src/time";
import type { DeskTree } from "../../../client/src/api/client";
import { hiddenSources, sourceFiles, type ViewRead, type ViewSummary } from "../../../client/src/views/view-model";
import { ToolPin } from "./tool-pins";
import { ViewScreen, type ViewHost } from "./view";

export const viewHost = (store: Store, agents?: readonly Agent[]): ViewHost => ({
  open: (id) => store.source.openView(id), edit: (e) => store.whileWriting(() => store.source.editView(e)), file: (f) => store.source.deskFile(f.repo, f.path),
  refused: () => store.credentialRefused(),
  access: {
    access: (f) => store.source.deskAccess(f),
    allow: (f, shown, agent, can) => store.whileWriting(() => store.source.allowAccess(f, shown, agent, can)),
    revoke: (f, agent) => store.whileWriting(() => store.source.revokeAccess(f, agent)),
  },
  ...(agents ? { agents } : {}),
});

const entriesOf = (tree: DeskTree | undefined, repo: string) => tree && [tree.inbox, ...tree.areas.flatMap((a) => a.repos)].find((r) => r.repo === repo)?.entries;

function fileLine(tree: DeskTree | undefined, repo: string, path: string): string | null {
  const held = entriesOf(tree, repo)?.find((e) => e.kind === "file" && e.path === path);
  return held?.kind === "file" ? [held.changed_by?.name, dateLabel(held.changed_at)].filter(Boolean).join(SEP) : null;
}

/** The one folder that holds every file a view compares, by the names the Desk shows. Null when the view hides a file's name, or has none or several. */
function folderOf(tree: DeskTree | undefined, { definition }: ViewRead): string | null {
  const files = sourceFiles(definition).filter((s) => s.item !== null).map((s) => s.file), first = files[0];
  if (!first || hiddenSources(definition).size) return null;
  const up = (path: string) => path.split("/").slice(0, -1), folders = up(first.path);
  if (files.some((f) => f.repo !== first.repo || up(f.path).join("/") !== folders.join("/"))) return null;
  const entries = entriesOf(tree, first.repo);
  return [first.repo === tree?.inbox.repo ? W.deskInbox : first.repo, ...folders.map((name, i) => {
    const at = folders.slice(0, i + 1).join("/"), held = entries?.find((e) => e.kind === "folder" && e.path === at);
    return (held?.kind === "folder" && held.goal?.title) || name;
  })].join("/");
}

export function ViewRoute({ id }: { id: string }) {
  const { store, model, wide } = useApp(), names = model.agents.map((a) => `${a.id}\0${agentName(model, a.id)}`).join("\n");
  const host = useMemo<ViewHost>(() => ({
    ...viewHost(store, model.agents.map((a) => ({ id: a.id, name: agentName(model, a.id) || a.id }))),
    watch: listener => store.watchView(listener),
    about: ({ repo, path }) => fileLine(store.get("desk"), repo, path),
  }), [store, names]);
  const frame = wide ? { place: (view: ViewRead | null) => [VIEW_WORD.view, view && folderOf(store.get("desk"), view)].filter(Boolean).join(SEP), close: <FrameClose /> } : undefined;
  return <ViewScreen id={id} io={host} frame={frame} />;
}

/** What is known of the core's list. `views` is null while it was never read; `failed` says that the last read did not work. */
interface ViewListState { readonly views: readonly ViewSummary[] | null; readonly failed: boolean }
const NOT_READ: ViewListState = { views: null, failed: false };
/** Live messages come every few seconds, and for this list the core reads every repository, so they renew it at most this often. */
const LIST_PAUSE_MS = 60_000;
/** Places that open together, such as the rail and the Desk, share one read. */
const LIST_FRESH_MS = 3000;

/** One list for every place that shows tools. It is read when a place opens, and forgotten when the last one closes. */
class ViewListReader {
  state = NOT_READ;
  private readonly places = new Set<() => void>();
  private reading = false;
  private again = false;
  private askedAt = 0;
  private use = 0;
  private stop = () => {};

  constructor(private readonly store: Store) {}

  watch(changed: () => void): () => void {
    if (!this.places.size) this.stop = this.store.watchView((urgent) => { if (urgent || Date.now() - this.askedAt >= LIST_PAUSE_MS) void this.read(); });
    this.places.add(changed);
    if (!this.reading && (!this.state.views || this.state.failed || Date.now() - this.askedAt >= LIST_FRESH_MS)) void this.read();
    return () => {
      this.places.delete(changed);
      if (this.places.size) return;
      this.stop();
      this.use += 1; this.reading = this.again = false; this.state = NOT_READ;
    };
  }

  private async read(): Promise<void> {
    if (this.reading) { this.again = true; return; }
    const use = this.use;
    this.reading = true;
    do {
      this.again = false; this.askedAt = Date.now();
      const result = await this.store.source.views().catch(() => null);
      if (use !== this.use) return;
      // A read that only failed keeps the last list. A refusal or a core without tools does not.
      this.state = result?.ok ? { views: result.views, failed: false } : result?.status === 404 ? { views: [], failed: false } : { views: result?.status === 403 ? null : this.state.views, failed: true };
      for (const changed of this.places) changed();
    } while (this.again);
    this.reading = false;
  }
}

const readers = new WeakMap<Store, ViewListReader>();
export function useViewList(): ViewListState {
  const { store } = useApp(), [, draw] = useState(0);
  let reader = readers.get(store);
  if (!reader) readers.set(store, reader = new ViewListReader(store));
  useEffect(() => reader.watch(() => draw((n) => n + 1)), [reader]);
  return reader.state;
}
/** Every view the person may know of, from the core's list; `null` while it is read or when it cannot be. */
export const useViews = () => useViewList().views;

export function ViewRows({ views, desk = false }: { views: readonly ViewSummary[]; desk?: boolean }) {
  const { selected } = useApp();
  return <ul class="rows view-list">{views.map((v) => { const to = href({ name: "view", id: v.id }); return <li key={v.id} class="row"><a href={to} class="desk-row" aria-current={selected === to ? "page" : undefined} onClick={linkClick} data-testid="view-row">{desk && <PanelIcon />}<span class="desk-name">{v.title}</span></a>{desk && <ToolPin view={v} />}</li>; })}</ul>;
}

/** A goal's views, among its results: the same views the Desk lists, opened by id. */
export function GoalViews({ goal }: { goal: string }) {
  const mine = useViews()?.filter((v) => v.goal === goal) ?? [];
  return mine.length ? <Box title={VIEW_WORD.views} testid="goal-views"><ViewRows views={mine} /></Box> : null;
}

/** A view's card in its agent's chat (MessageRef kind `view`): the title it had when the card was written and the agent's
 *  one line on what it is for; it opens the newest view. */
export function ViewCard({ id, title, line }: { id: string; title?: string; line?: string }) {
  return (
    <a class="item-card view-card" href={href({ name: "view", id })} onClick={linkClick} data-testid="view-card" data-view={id}>
      <span class="view-card-mark" aria-hidden="true" />
      <span class="view-card-text"><span class="title one-line" data-testid="view-card-title">{title || VIEW_WORD.view}</span>{line ? <span class="sub one-line">{line}</span> : null}</span>
    </a>
  );
}
