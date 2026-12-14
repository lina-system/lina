import { createPortal } from "preact/compat";
import { useState } from "preact/hooks";
import type { NodeInvite, RecordNode } from "../api/client";
import type { Source, WriteResult } from "../data/source";
import { KoreanInput } from "../korean-input";
import { devicesOf, joinCommand, nodeLine, nodeMeasure } from "../model/settings";
import { href, navigate } from "../router";
import { span } from "../time";
import { ErrorLine, useApp, useDismiss } from "../ui/parts";
import { useSettingsEdits } from "../ui/settings-edits";
import { CODE_WORD, SEP, W } from "../words";
import { ChoiceRow, SettingRow } from "./settings";
import { writeError } from "./write-error";

type JoinStep = { readonly kind: "naming" } | { readonly kind: "invited"; readonly invite: NodeInvite } | { readonly kind: "joined"; readonly node: RecordNode };

export function joinStep(invite: NodeInvite | null, nodes: readonly RecordNode[]): JoinStep {
  if (!invite) return { kind: "naming" };
  // A node holds its token a moment before its first report, which is what carries the machine it measured.
  const node = nodes.find((e) => e.name === invite.name && e.joined && e.seenAt !== null);
  return node ? { kind: "joined", node } : { kind: "invited", invite };
}

// The phone's sheet style reads `.stack ~ .settings-sheet`, so the sheet is drawn beside the stack, as the rollback sheet is.
const sheetHost = () => document.querySelector(".stack")?.parentElement ?? document.body;

function JoinSheet({ onClose, renewed = null }: { onClose: () => void; renewed?: NodeInvite | null }) {
  const { store } = useApp(), [name, setName] = useState(""), [invite, setInvite] = useState<NodeInvite | null>(renewed), [busy, setBusy] = useState(false), [error, setError] = useState<string>(), [copied, setCopied] = useState(false);
  const step = joinStep(invite, store.get("devices")?.nodes ?? []), text = name.trim(), command = invite ? joinCommand(window.location.origin, invite) : "";
  useDismiss(true, onClose);
  const send = async () => {
    if (!text || busy) return;
    setBusy(true); setError(undefined);
    const result = await store.write((source) => source.inviteNode(text));
    if (result.ok) setInvite(result.data); else setError(writeError("invite", result));
    setBusy(false);
  };
  const copy = (command: string) => void navigator.clipboard?.writeText(command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return createPortal(
    <>
      <div class="settings-scrim" aria-hidden="true" onClick={onClose} />
      <div class="settings-sheet" role="dialog" aria-modal="true" aria-label={W.nodeJoin} data-testid="node-sheet" data-step={step.kind}>
        {step.kind === "naming" ? (
          <>
            <KoreanInput label={W.nodeName} value={name} onValue={setName} onEnter={() => void send()} disabled={busy} inline autoFocus />
            <ErrorLine line={error} />
            <button type="button" class="settings-sheet-button" disabled={!text || busy} onClick={() => void send()} data-testid="node-invite">{W.nodeInvite}</button>
          </>
        ) : step.kind === "invited" ? (
          <>
            <pre class="md-code node-command" data-testid="node-command"><code>{command}</code></pre>
            <button type="button" class="settings-sheet-button" onClick={() => copy(command)} data-testid="node-copy">{copied ? CODE_WORD.copied : CODE_WORD.copy}</button>
            <p class="settings-sheet-text" data-testid="node-waiting">{[W.nodeWaiting, W.nodeValid(span(step.invite.expires_in))].join(SEP)}</p>
          </>
        ) : (
          <>
            <p class="settings-sheet-text" data-testid="node-joined">{[step.node.name, W.nodeJoined].join(SEP)}</p>
            <p class="settings-sheet-text" data-testid="node-measured">{nodeMeasure(step.node)}</p>
          </>
        )}
        <button type="button" class="settings-sheet-button" onClick={onClose} data-testid="node-close">{step.kind === "naming" ? W.cancel : W.close}</button>
      </div>
    </>,
    sheetHost(),
  );
}

export function NodesScreen() {
  const { store } = useApp(), edits = useSettingsEdits(), [joining, setJoining] = useState(false), devices = store.get("devices");
  if (!devices) return <p class="empty">{store.status("devices") === "pending" ? W.loading : W.readFailed()}</p>;
  const rows = devicesOf(edits.settings(), devices).filter((r) => r.role === "work"), waiting = devices.nodes.filter((n) => !n.joined);
  return (
    <div class="list settings nodes" data-testid="screen-nodes">
      <div class="settings-actions"><button type="button" class="text-button" onClick={() => setJoining(true)} data-testid="node-join">{W.nodeJoin}</button></div>
      {rows.length || waiting.length ? (
        <section class="settings-group">
          <ul class="rows" aria-label={W.nodes}>
            {rows.map((row) => <SettingRow key={row.name} to={href({ name: "setting", page: `device/${row.name}` })} title={row.name} sub={nodeLine(row)} testid="node-row" />)}
            {waiting.map((node) => <SettingRow key={node.name} to={href({ name: "setting", page: `device/${node.name}` })} title={node.name} sub={W.nodeWaiting} testid="node-row" />)}
          </ul>
        </section>
      ) : <p class="empty">{W.empty}</p>}
      {joining ? <JoinSheet onClose={() => setJoining(false)} /> : null}
    </div>
  );
}

type ActionKind = "rename" | "keeper" | "renew" | "remove";
type Sheet = { readonly kind: ActionKind } | { readonly kind: "renewed"; readonly invite: NodeInvite };
const ACTION_TITLE: Readonly<Record<ActionKind, string>> = { rename: W.nodeName, keeper: W.nodeKeeper, renew: W.nodeRenew, remove: W.nodeRemove };

function ActionSheet({ kind, node, onClose, onRenewed }: { kind: ActionKind; node: RecordNode; onClose: () => void; onRenewed: (invite: NodeInvite) => void }) {
  const { store } = useApp(), [text, setText] = useState(kind === "rename" ? node.name : ""), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const title = ACTION_TITLE[kind], typed = text.trim(), agents = store.get("agents")?.agents ?? [];
  // The answer decides where the page goes and which code it shows, so the sheet stays until it comes.
  const dismiss = () => { if (!busy) onClose(); };
  useDismiss(true, dismiss);
  const send = async <T,>(write: (source: Source) => Promise<WriteResult<T>>, done: (data: T) => void) => {
    if (busy) return;
    setBusy(true); setError(undefined);
    const result = await store.write(write);
    if (result.ok) return done(result.data);
    setError(writeError("node", result)); setBusy(false);
  };
  const rename = () => {
    if (typed && typed !== node.name) void send((s) => s.updateNode(node.name, { name: typed }), (d) => { onClose(); navigate(href({ name: "setting", page: `device/${d.name}` }), { replace: true }); });
  };
  const confirm = () => {
    if (typed !== node.name) return;
    void send((s) => s.removeNode(node.name, kind === "renew"), (d) => {
      if (d.action === "renewed") return onRenewed(d.invite);
      onClose(); navigate(href({ name: "nodes" }), { replace: true });
    });
  };
  return createPortal(
    <>
      <div class="settings-scrim" aria-hidden="true" onClick={dismiss} />
      <div class="settings-sheet" role="dialog" aria-modal="true" aria-label={[node.name, title].join(SEP)} data-testid="node-action-sheet" data-step={kind}>
        {kind === "rename" ? (
          <>
            <KoreanInput label={W.nodeName} value={text} onValue={setText} onEnter={rename} disabled={busy} inline autoFocus />
            <button type="button" class="settings-sheet-button" disabled={!typed || typed === node.name || busy} onClick={rename} data-testid="node-save">{W.save}</button>
          </>
        ) : kind === "keeper" ? (
          <ul class="rows settings-sheet-list" aria-label={W.nodeKeeper}>
            {agents.map((agent) => <ChoiceRow key={agent.id} title={agent.name} chosen={agent.id === node.keeper} disabled={busy} onChoose={() => void send((s) => s.updateNode(node.name, { keeper: agent.id }), onClose)} />)}
          </ul>
        ) : (
          <>
            <p class="settings-sheet-text" data-testid="node-confirm-text">{[node.name, title].join(SEP)}</p>
            <KoreanInput label={W.nodeName} value={text} onValue={setText} onEnter={confirm} disabled={busy} inline autoFocus />
            <button type="button" class="settings-sheet-button" disabled={typed !== node.name || busy} onClick={confirm} data-testid="node-confirm">{title}</button>
          </>
        )}
        <ErrorLine line={error} />
        <button type="button" class="settings-sheet-button" disabled={busy} onClick={dismiss} data-testid="node-close">{W.cancel}</button>
      </div>
    </>,
    sheetHost(),
  );
}

export function NodeActions({ node, locked }: { node: RecordNode; locked: boolean }) {
  const { store } = useApp(), [sheet, setSheet] = useState<Sheet | null>(null), close = () => setSheet(null);
  const keeper = store.get("agents")?.agents.find((a) => a.id === node.keeper)?.name ?? node.keeper;
  const edit = (kind: "rename" | "keeper", sub: string, testid: string, button: string) => (
    <SettingRow title={ACTION_TITLE[kind]} sub={sub} testid={testid} control={<button type="button" class="text-button" aria-label={`${ACTION_TITLE[kind]} ${W.edit}`} disabled={locked} onClick={() => setSheet({ kind })} data-testid={button}>{W.edit}</button>} />
  );
  const danger = (kind: "renew" | "remove") => <li class="row settings-row"><button type="button" class="row-button settings-danger" disabled={locked} onClick={() => setSheet({ kind })} data-testid={`node-${kind}`}>{ACTION_TITLE[kind]}</button></li>;
  return (
    <>
      <section class="settings-group"><ul class="rows" aria-label={W.nodes}>{edit("rename", node.name, "node-name", "node-rename")}{edit("keeper", keeper, "node-keeper", "node-keeper-edit")}</ul></section>
      <section class="settings-group"><ul class="rows" aria-label={[W.nodeRenew, W.nodeRemove].join(SEP)}>{danger("renew")}{danger("remove")}</ul></section>
      {sheet?.kind === "renewed" ? <JoinSheet renewed={sheet.invite} onClose={close} /> : sheet ? <ActionSheet kind={sheet.kind} node={node} onClose={close} onRenewed={(invite) => setSheet({ kind: "renewed", invite })} /> : null}
    </>
  );
}
