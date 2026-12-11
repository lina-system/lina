import { createPortal } from "preact/compat";
import { useState } from "preact/hooks";
import type { NodeInvite, RecordNode } from "../api/client";
import { KoreanInput } from "../korean-input";
import { devicesOf, joinCommand, nodeLine, nodeMeasure } from "../model/settings";
import { href } from "../router";
import { span } from "../time";
import { ErrorLine, useApp, useDismiss } from "../ui/parts";
import { useSettingsEdits } from "../ui/settings-edits";
import { CODE_WORD, SEP, W } from "../words";
import { SettingRow } from "./settings";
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

function JoinSheet({ onClose }: { onClose: () => void }) {
  const { store } = useApp(), [name, setName] = useState(""), [invite, setInvite] = useState<NodeInvite | null>(null), [busy, setBusy] = useState(false), [error, setError] = useState<string>(), [copied, setCopied] = useState(false);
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
            {waiting.map((node) => <SettingRow key={node.name} title={node.name} sub={W.nodeWaiting} testid="node-row" />)}
          </ul>
        </section>
      ) : <p class="empty">{W.empty}</p>}
      {joining ? <JoinSheet onClose={() => setJoining(false)} /> : null}
    </div>
  );
}
