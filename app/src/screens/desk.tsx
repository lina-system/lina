import type { ComponentChildren } from "preact";
import { useEffect, useState } from "preact/hooks";
import type { DeskRepo } from "../api/client";
import type { DeskFile } from "../data/source";
import { deskNodes, kindLabel, sizeLabel, type DeskNode } from "../model/desk";
import { FileIcon, FolderIcon } from "../ui/icons";
import { useApp } from "../ui/parts";
import { SEP, W } from "../words";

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
  if (!tree) {
    const status = store.status("desk");
    if (status === "pending") return <p class="empty">{W.loading}</p>;
    return status === "failed" ? <p class="empty">{W.readFailed()}</p> : null;
  }
  const toggle = (key: string) =>
    setOpen((was) => {
      const next = new Set(was);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  const nodes = (repo: DeskRepo, depth: number) => <Nodes repo={repo.repo} nodes={deskNodes(repo)} depth={depth} open={open} toggle={toggle} />;
  return (
    <div class="list desk" data-testid="screen-desk">
      {tree.inbox.entries.length ? (
        <section class="list-section">
          <h2 class="section-head">
            <span>{W.deskInbox}</span>
          </h2>
          <ul class="rows desk-tree">{nodes(tree.inbox, 0)}</ul>
        </section>
      ) : null}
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
                <Folder key={key} name={area} depth={0} open={open.has(key)} onToggle={() => toggle(key)}>
                  {own
                    ? nodes(repos[0], 1)
                    : repos.map((repo) => {
                        const repoKey = `repo:${repo.repo}`;
                        return (
                          <Folder key={repoKey} name={repo.repo} depth={1} open={open.has(repoKey)} onToggle={() => toggle(repoKey)}>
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

function Nodes({ repo, nodes, depth, open, toggle }: { repo: string; nodes: readonly DeskNode[]; depth: number; open: ReadonlySet<string>; toggle: (key: string) => void }) {
  return (
    <>
      {nodes.map((node) => {
        const key = `${repo}/${node.path}`;
        return node.kind === "folder" ? (
          <Folder key={key} name={node.name} depth={depth} open={open.has(key)} onToggle={() => toggle(key)}>
            <Nodes repo={repo} nodes={node.children} depth={depth + 1} open={open} toggle={toggle} />
          </Folder>
        ) : (
          <File key={key} repo={repo} node={node} depth={depth} open={open.has(key)} onToggle={() => toggle(key)} />
        );
      })}
    </>
  );
}

function Folder({ name, depth, open, onToggle, children }: { name: string; depth: number; open: boolean; onToggle: () => void; children: ComponentChildren }) {
  return (
    <li>
      <button type="button" class="desk-row" style={{ "--depth": depth }} aria-expanded={open} onClick={onToggle}>
        <FolderIcon />
        <span class="desk-name">{name}</span>
      </button>
      {open ? <ul>{children}</ul> : null}
    </li>
  );
}

function File({ repo, node, depth, open, onToggle }: { repo: string; node: DeskNode; depth: number; open: boolean; onToggle: () => void }) {
  return (
    <li>
      <button type="button" class="desk-row" style={{ "--depth": depth }} aria-expanded={open} onClick={onToggle}>
        <FileIcon />
        <span class="desk-name">{node.name}</span>
      </button>
      {open ? <FileFacts repo={repo} node={node} depth={depth} /> : null}
    </li>
  );
}

/** An open file's size and kind; a large file's size is the one its pointer names. */
function FileFacts({ repo, node, depth }: { repo: string; node: DeskNode; depth: number }) {
  const { store } = useApp();
  const [file, setFile] = useState<DeskFile | null>(null);
  useEffect(() => {
    let live = true;
    void store.source.deskFile(repo, node.path).then((answer) => live && setFile(answer));
    return () => {
      live = false;
    };
  }, [store, repo, node.path]);
  const facts = !file ? W.loading : file.ok ? [sizeLabel(file.size), kindLabel(node.name)].filter(Boolean).join(SEP) : W.readFailed();
  return (
    <p class="desk-facts" style={{ "--depth": depth }} data-testid="desk-facts">
      {facts}
    </p>
  );
}
