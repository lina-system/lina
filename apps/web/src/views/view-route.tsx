// A view opened from the Desk, a card or a goal: always by its id, so a moved folder or a new definition opens the same view.
import { useEffect, useMemo, useState } from "preact/hooks";
import type { Source } from "../../../client/src/data/source";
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

export const viewHost = (source: Source, agents?: readonly Agent[]): ViewHost => ({
  open: (id) => source.openView(id), edit: (e) => source.editView(e), file: (f) => source.deskFile(f.repo, f.path),
  access: { access: (f) => source.deskAccess(f), allow: (f, shown, agent, can) => source.allowAccess(f, shown, agent, can), revoke: (f, agent) => source.revokeAccess(f, agent) },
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
    ...viewHost(store.source, model.agents.map((a) => ({ id: a.id, name: agentName(model, a.id) || a.id }))),
    watch: listener => store.watchView(listener),
    about: ({ repo, path }) => fileLine(store.get("desk"), repo, path),
  }), [store, names]);
  const frame = wide ? { place: (view: ViewRead | null) => [VIEW_WORD.view, view && folderOf(store.get("desk"), view)].filter(Boolean).join(SEP), close: <FrameClose /> } : undefined;
  return <ViewScreen id={id} io={host} frame={frame} />;
}

/** Every view the person may know of, from the core's list; `null` while it is read or when it cannot be. */
export function useViews(): readonly ViewSummary[] | null {
  const { store } = useApp(), [views, setViews] = useState<readonly ViewSummary[] | null>(null);
  useEffect(() => {
    let live = true, reading = false, again = false;
    const read = async () => {
      if (reading) { again = true; return; }
      reading = true;
      do {
        again = false;
        const result = await store.source.views().catch(() => null);
        if (live) setViews(result?.ok ? result.views : null);
      } while (live && again);
      reading = false;
    };
    void read();
    const stop = store.watchView(() => void read());
    return () => { live = false; stop(); };
  }, [store]);
  return views;
}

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
