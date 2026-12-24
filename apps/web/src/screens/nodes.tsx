import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useState } from "preact/hooks";
import type { NodeInvite, RecordNode } from "../../../client/src/api/client";
import type { Source, WriteResult } from "../../../client/src/data/source";
import { KoreanInput } from "../korean-input";
import { capOf, devicesOf, hasReport, joinCommand, nodeLine, nodeMeasure } from "../../../client/src/model/settings";
import { back, currentPath, href, navigate, openPage } from "../router";
import { span } from "../../../client/src/time";
import { ErrorLine, Link, useApp, useDismiss } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { useSettingsEdits } from "../ui/settings-edits";
import { CODE_WORD, SEP, W } from "../../../client/src/words";
import { ChoiceRow, Group, pageHref, SettingRow } from "./settings-parts";
import { writeError } from "./write-error";
import "./nodes.css";

type JoinStep = { readonly kind: "naming" } | { readonly kind: "invited"; readonly invite: NodeInvite } | { readonly kind: "joined"; readonly node: RecordNode };

export function joinStep(invite: NodeInvite | null, nodes: readonly RecordNode[]): JoinStep {
  if (!invite) return { kind: "naming" };
  // A node holds its token a moment before its first report, which is what carries the machine it measured.
  const node = nodes.find((e) => e.name === invite.name && hasReport(e) && e.seenAt !== null);
  return node ? { kind: "joined", node } : { kind: "invited", invite };
}

function NodeForm({ title, testid, step, onClose, busy, children }: { title: string; testid: string; step: string; onClose: () => void; busy?: boolean; children: ComponentChildren }) {
  const { wide } = useApp();
  useDismiss(wide, onClose);
  if (!wide) return <PhonePage title={title} testid={testid} step={step} closeId="node-close" onBack={onClose} bodyClass="node-form">{children}</PhonePage>;
  return createPortal(<>
    <div class="settings-scrim" aria-hidden="true" onClick={onClose} />
    <div class="settings-sheet" role="dialog" aria-modal="true" aria-label={title} data-testid={testid} data-step={step}>
      {children}
      <button type="button" class="settings-sheet-button" disabled={busy} onClick={onClose} data-testid="node-close">{step === "invited" || step === "joined" ? W.close : W.cancel}</button>
    </div>
  </>, document.body);
}

function JoinSheet({ onClose, renewed = null }: { onClose: () => void; renewed?: NodeInvite | null }) {
  const { store } = useApp(), [name, setName] = useState(""), [invite, setInvite] = useState<NodeInvite | null>(renewed), [busy, setBusy] = useState(false), [error, setError] = useState<string>(), [copied, setCopied] = useState(false);
  const step = joinStep(invite, store.get("devices")?.nodes ?? []), text = name.trim(), command = invite ? joinCommand(window.location.origin, invite) : "";
  const send = async () => {
    if (!text || busy) return;
    setBusy(true); setError(undefined);
    const result = await store.write((source) => source.inviteNode(text));
    if (result.ok) setInvite(result.data); else setError(writeError("invite", result));
    setBusy(false);
  };
  const copy = (command: string) => void navigator.clipboard?.writeText(command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return (
      <NodeForm title={W.nodeJoin} testid="node-sheet" step={step.kind} onClose={onClose}>
        {step.kind === "naming" ? (
          <>
            <KoreanInput label={W.nodeName} value={name} onValue={setName} onEnter={() => void send()} disabled={busy} autoFocus />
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
      </NodeForm>
  );
}

function NodeRow({ name, load, assigned = "", state, alert = false, live }: { name: string; load?: string; assigned?: string; state: string; alert?: boolean; live?: RecordNode["live"] }) {
  const { selected } = useApp(), to = pageHref(`device/${name}`);
  return (
    <li class="row" data-testid="node-row">
      <Link href={to} class="node-cells" current={selected === to} label={[name, load && `${W.nodeLoad} ${load}`, assigned && `${W.nodeAssigned} ${assigned}`, state].filter(Boolean).join(SEP)}>
        <span class="title wrap-line">{name}</span><span>{load}</span><span>{assigned}</span><span class={alert ? "sub wrap-line is-red" : "sub wrap-line"}>{state}</span>
      </Link>
      {live && <div class="sub node-capacity" data-testid="node-capacity">{[
        live.disk_mib === 0 ? W.nodeDisk : W.nodePressure[live.pressure],
        W.memoryGb(Number((live.avail_memory_mib / 1024).toFixed(1))),
        W.cpuCount(Number(live.avail_cpus.toFixed(2))), W.gpuCount(live.free_gpus.length),
      ].join(SEP)}</div>}
    </li>
  );
}

export function NodesScreen() {
  const { store, wide, page } = useApp(), edits = useSettingsEdits(), [joining, setJoining] = useState(false), devices = store.get("devices");
  if (!devices) return <p class="empty">{store.status("devices") === "pending" ? W.loading : W.readFailed()}</p>;
  const rows = devicesOf(edits.settings(), devices).filter((r) => r.role === "work"), waiting = devices.nodes.filter((n) => !hasReport(n));
  const join = (look: string) => <button type="button" class={look} onClick={() => wide ? setJoining(true) : openPage("join")} data-testid="node-join">{W.nodeJoin}</button>;
  return (
    <div class="list settings nodes" data-testid="screen-nodes">
      {rows.length || waiting.length ? (
        <>
          <div class="node-bar">{join("text-button")}</div>
          <ul class="rows group-card" aria-label={W.nodes}>
            <li class="node-cells node-head" aria-hidden="true"><span>{W.machine}</span><span>{W.nodeLoad}</span><span>{W.nodeAssigned}</span><span>{W.nodeState}</span></li>
            {rows.map((row) => {
              const live = devices.nodes.find((node) => node.name === row.name)?.live;
              const cap = live ? live.cap : capOf(row);
              return <NodeRow key={row.name} name={row.name} load={cap === undefined ? String(row.running) : `${row.running} / ${cap}`} live={row.connected ? live : undefined} assigned={row.device.off ? W.switchOff : W.switchOn} state={nodeLine(row)} alert={row.connected === false || row.tools.some((tool) => tool.state === "failing")} />;
            })}
            {waiting.map((node) => <NodeRow key={node.name} name={node.name} state={W.nodeWaiting} />)}
          </ul>
        </>
      ) : <div class="nodes-empty"><h2>{W.nodesEmpty}</h2>{join("settings-save")}</div>}
      {(wide ? joining : page === "join") ? <JoinSheet onClose={wide ? () => setJoining(false) : back} /> : null}
    </div>
  );
}

type ActionKind = "rename" | "keeper" | "renew" | "remove";
type Sheet = { readonly kind: ActionKind } | { readonly kind: "renewed"; readonly invite: NodeInvite };
const ACTION_TITLE: Readonly<Record<ActionKind, string>> = { rename: W.nodeName, keeper: W.nodeKeeper, renew: W.nodeRenew, remove: W.nodeRemove };

function ActionSheet({ kind, node, onClose, onRenewed }: { kind: ActionKind; node: RecordNode; onClose: () => void; onRenewed: (invite: NodeInvite) => void }) {
  const { store, wide } = useApp(), [text, setText] = useState(kind === "rename" ? node.name : ""), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const title = ACTION_TITLE[kind], typed = text.trim(), agents = store.get("agents")?.agents ?? [];
  // The answer decides where the page goes and which code it shows, so the sheet stays until it comes.
  const dismiss = () => { if (!busy) onClose(); };
  const finish = (target: string) => {
    if (wide) onClose();
    // navigate drops the phone action page before replacing the detail or rewinding to its list.
    navigate(target, { replace: true });
  };
  const send = async <T,>(write: (source: Source) => Promise<WriteResult<T>>, done: (data: T) => void) => {
    if (busy) return;
    setBusy(true); setError(undefined);
    const result = await store.write(write);
    if (result.ok) return done(result.data);
    setError(writeError("node", result)); setBusy(false);
  };
  const rename = () => {
    if (typed && typed !== node.name) void send((s) => s.updateNode(node.name, { name: typed }), (d) => finish(href({ name: "setting", page: `device/${d.name}` })));
  };
  const confirm = () => {
    if (typed !== node.name) return;
    void send((s) => s.removeNode(node.name, kind === "renew"), (d) => {
      if (d.action === "renewed") return onRenewed(d.invite);
      const list = [...currentPath()].reverse().find(hash => hash === "#/nodes" || hash === "#/settings/device" || hash === "#/settings/devices");
      finish(list ?? href({ name: "nodes" }));
    });
  };
  return (
      <NodeForm title={[node.name, title].join(SEP)} testid="node-action-sheet" step={kind} onClose={dismiss} busy={busy}>
        {kind === "rename" ? (
          <>
            <KoreanInput label={W.nodeName} value={text} saved={node.name} onValue={setText} onEnter={rename} disabled={busy} autoFocus />
            <button type="button" class="settings-sheet-button" disabled={!typed || typed === node.name || busy} onClick={rename} data-testid="node-save">{W.save}</button>
          </>
        ) : kind === "keeper" ? (
          <ul class="rows settings-sheet-list" aria-label={W.nodeKeeper}>
            {agents.map((agent) => <ChoiceRow key={agent.id} title={agent.name} chosen={agent.id === node.keeper} disabled={busy} onChoose={() => void send((s) => s.updateNode(node.name, { keeper: agent.id }), onClose)} />)}
          </ul>
        ) : (
          <>
            <p class="settings-sheet-text" data-testid="node-confirm-text">{[node.name, title].join(SEP)}</p>
            <KoreanInput label={W.nodeName} value={text} onValue={setText} onEnter={confirm} disabled={busy} autoFocus />
            <button type="button" class="settings-sheet-button" disabled={typed !== node.name || busy} onClick={confirm} data-testid="node-confirm">{title}</button>
          </>
        )}
        <ErrorLine line={error} />
      </NodeForm>
  );
}

export function NodeActions({ node, locked }: { node: RecordNode; locked: boolean }) {
  const { store, wide, page } = useApp(), [local, setSheet] = useState<Sheet | null>(null);
  const sheet = wide ? local : page && Object.hasOwn(ACTION_TITLE, page) ? (local?.kind === "renewed" && page === "renew" ? local : { kind: page as ActionKind }) : null;
  const close = () => { setSheet(null); if (!wide) back(); };
  const keeper = store.get("agents")?.agents.find((a) => a.id === node.keeper)?.name ?? node.keeper;
  const act = (kind: ActionKind, word: string, label: string, testid: string) => (
    <button type="button" class={kind === "remove" ? "text-button settings-danger" : "text-button"} aria-label={label} disabled={locked} onClick={() => wide ? setSheet({ kind }) : openPage(kind)} data-testid={testid}>{word}</button>
  );
  return (
    <>
      <Group title={W.nodes}>
        <SettingRow title={W.nodeName} sub={node.name} testid="node-name" control={act("rename", W.edit, `${W.nodeName} ${W.edit}`, "node-rename")} />
        <SettingRow title={W.nodeKeeper} sub={keeper} testid="node-keeper" control={act("keeper", W.edit, `${W.nodeKeeper} ${W.edit}`, "node-keeper-edit")} />
        <SettingRow title={W.nodeToken} control={act("renew", W.renew, W.nodeRenew, "node-renew")} />
        <SettingRow title={W.nodes} control={act("remove", W.takeOut, W.nodeRemove, "node-remove")} />
      </Group>
      {sheet?.kind === "renewed" ? <JoinSheet renewed={sheet.invite} onClose={close} /> : sheet ? <ActionSheet kind={sheet.kind} node={node} onClose={close} onRenewed={(invite) => setSheet({ kind: "renewed", invite })} /> : null}
    </>
  );
}
