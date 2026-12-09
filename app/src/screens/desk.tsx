import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { DeskRepo } from "../api/client";
import { deskNodes, type DeskNode } from "../model/desk";
import { href, linkClick } from "../router";
import { FileIcon, FolderIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { W } from "../words";

/**
 * The Desk (lina-app#78): the inbox, then each area, every folder opening in place, so a file is two to four taps from
 * the tab. An area whose one repository is named as the area opens straight onto that repository's folders and files.
 */
export function DeskScreen() {
  const { store } = useApp();
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  // No change event names the Desk: each visit after the first reads the tree again, so the forge's new files show.
  useEffect(() => {
    if (store.status("desk") !== "pending") void store.invalidate([["desk"]]);
  }, [store]);
  const tree = store.get("desk");
  if (!tree) return <p class="empty">{store.status("desk") === "pending" ? W.loading : W.readFailed()}</p>;
  const toggle = (key: string) =>
    setOpen((was) => {
      const next = new Set(was);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  const nodes = (repo: DeskRepo, depth: number) => <Nodes repo={repo.repo} nodes={deskNodes(repo)} depth={depth} open={open} toggle={toggle} />;
  return (
    <div class="list desk" data-testid="screen-desk">
      <section class="list-section">
        <h2 class="section-head">
          <span>{W.deskInbox}</span>
        </h2>
        {tree.inbox.entries.length ? <ul class="rows desk-tree">{nodes(tree.inbox, 0)}</ul> : <p class="empty">{W.empty}</p>}
      </section>
      {tree.areas.length ? (
        <section class="list-section">
          <h2 class="section-head">
            <span>{W.deskAreas}</span>
          </h2>
          <ul class="rows desk-tree">
            {tree.areas.map(({ area, repos }) => {
              const key = `area:${area}`;
              const own = repos.length === 1 && repos[0].repo === area;
              return (
                <Folder key={key} name={area} depth={0} open={open.has(key)} empty={own ? deskNodes(repos[0]).length === 0 : repos.length === 0} onToggle={() => toggle(key)}>
                  {own
                    ? nodes(repos[0], 1)
                    : repos.map((repo) => {
                        const repoKey = `repo:${repo.repo}`;
                        return (
                          <Folder key={repoKey} name={repo.repo} depth={1} open={open.has(repoKey)} empty={deskNodes(repo).length === 0} onToggle={() => toggle(repoKey)}>
                            {nodes(repo, 2)}
                          </Folder>
                        );
                      })}
                </Folder>
              );
            })}
          </ul>
        </section>
      ) : null}
    </div>
  );
}

export function Nodes({ repo, nodes, depth, open, toggle }: { repo: string; nodes: readonly DeskNode[]; depth: number; open: ReadonlySet<string>; toggle: (key: string) => void }) {
  return (
    <>
      {nodes.map((node) => {
        const key = `${repo}/${node.path}`;
        return node.kind === "folder" ? (
          <Folder key={key} name={node.name} depth={depth} open={open.has(key)} empty={node.children.length === 0} onToggle={() => toggle(key)}>
            <Nodes repo={repo} nodes={node.children} depth={depth + 1} open={open} toggle={toggle} />
          </Folder>
        ) : (
          <File key={key} repo={repo} node={node} depth={depth} />
        );
      })}
    </>
  );
}

function Folder({ name, depth, open, empty, onToggle, children }: { name: string; depth: number; open: boolean; empty?: boolean; onToggle: () => void; children: ComponentChildren }) {
  return (
    <li>
      <button type="button" class="desk-row" style={{ "--depth": depth }} aria-expanded={open} onClick={onToggle}>
        <FolderIcon />
        <span class="desk-name">{name}</span>
      </button>
      {open ? <ul>{empty ? <li><p class="empty">{W.empty}</p></li> : children}</ul> : null}
    </li>
  );
}

function File({ repo, node, depth }: { repo: string; node: DeskNode; depth: number }) {
  const { selected } = useApp();
  const to = href({ name: "file", repo, path: node.path });
  return (
    <li>
      <a href={to} class="desk-row" style={{ "--depth": depth }} aria-current={selected === to ? "page" : undefined} onClick={linkClick}>
        <FileIcon />
        <span class="desk-name">{node.name}</span>
      </a>
    </li>
  );
}
