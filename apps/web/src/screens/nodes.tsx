import type { ComponentChildren } from "preact";
import { createPortal } from "preact/compat";
import { useEffect, useState } from "preact/hooks";
import type { NodeInvite, RecordNode } from "../../../client/src/api/client";
import type { Source, WriteResult } from "../../../client/src/data/source";
import type { Store } from "../../../client/src/data/store";
import { KoreanInput } from "../korean-input";
import { capOf, connectionWord, devicesOf, gib, hasReport, joinCommand, lacksSpace, nodeLine, nodeMeasure, type DeviceRow } from "../../../client/src/model/settings";
import { back, currentPath, href, navigate, openPage } from "../router";
import { span } from "../../../client/src/time";
import { ErrorLine, Link, useApp, useDismiss } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { useSettingsEdits } from "../ui/settings-edits";
import { SETTINGS_WORD as S } from "../../../client/src/settings-words";
import { CODE_WORD, SEP, W } from "../../../client/src/words";
import { LaptopIcon } from "../ui/icons";
import { ChoiceRow, Group, pageHref, Pill, type PillState, SettingRow } from "./settings-parts";
import { ToolSignIn } from "./settings/machine-tools";
import { Columns, DialogHead, ReadOnly, Stats } from "./settings/parts";
import { HeaderEnd, SettingsShell } from "./settings/shell";
import { writeError } from "./write-error";
import "./nodes.css";

type JoinStep = { readonly kind: "naming" } | { readonly kind: "invited"; readonly invite: NodeInvite } | { readonly kind: "joined"; readonly node: RecordNode };

export function joinStep(invite: NodeInvite | null, nodes: readonly RecordNode[]): JoinStep {
  if (!invite) return { kind: "naming" };
  // A node holds its token a moment before its first report, which is what carries the machine it measured.
  const node = nodes.find((e) => e.name === invite.name && hasReport(e) && e.seenAt !== null);
  return node ? { kind: "joined", node } : { kind: "invited", invite };
}

type FormAction = { word: string; disabled: boolean; run: () => void; testid: string; danger?: boolean };
type NodeFormProps = { title: string; testid: string; step: string; onClose: () => void; busy?: boolean; error?: string; action?: FormAction; children: ComponentChildren };
function NodeForm({ title, testid, step, onClose, busy, error, action, children }: NodeFormProps) {
  const { wide } = useApp();
  useDismiss(wide, onClose);
  const send = (look: string) => action && <button type="button" class={look} disabled={action.disabled} onClick={action.run} data-testid={action.testid}>{action.word}</button>;
  if (!wide) return <PhonePage title={title} testid={testid} step={step} closeId="node-close" onBack={onClose} bodyClass="node-form">{children}<ErrorLine line={error} />{send("settings-sheet-button")}</PhonePage>;
  return createPortal(<>
    <div class="settings-scrim" aria-hidden="true" onClick={onClose} />
    <div class="settings-sheet settings-dialog" role="dialog" aria-modal="true" aria-label={title} data-testid={testid} data-step={step}>
      <DialogHead title={title} disabled={busy} onClose={onClose} />
      {children}
      <ErrorLine line={error} />
      <span class="settings-ask-actions">
        <button type="button" class="settings-plain" disabled={busy} onClick={onClose} data-testid="node-close">{step === "invited" || step === "joined" ? W.close : W.cancel}</button>
        {send(action?.danger ? "settings-save is-danger" : "settings-save")}
      </span>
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
  const copy = () => void navigator.clipboard?.writeText(command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  const action: FormAction | undefined = step.kind === "naming" ? { word: W.nodeInvite, disabled: !text || busy, run: () => void send(), testid: "node-invite" }
    : step.kind === "invited" ? { word: copied ? CODE_WORD.copied : CODE_WORD.copy, disabled: false, run: copy, testid: "node-copy" } : undefined;
  return (
      <NodeForm title={W.nodeJoin} testid="node-sheet" step={step.kind} onClose={onClose} error={step.kind === "naming" ? error : undefined} action={action}>
        {step.kind === "naming" ? (
          <KoreanInput label={W.nodeName} placeholder={S.example.node} value={name} onValue={setName} onEnter={() => void send()} disabled={busy} autoFocus />
        ) : step.kind === "invited" ? (
          <>
            <pre class="md-code node-command" data-testid="node-command"><code>{command}</code></pre>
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
      {live && <div class="sub node-capacity" data-testid="node-capacity">{[roomPill(live).text, roomLine(live)].join(SEP)}</div>}
    </li>
  );
}

type Live = NonNullable<RecordNode["live"]>;
/** Running tasks hold space until they end, so a shortage beside them is a wait and no fault of the disk. */
export const shortage = (live: Live) => (live.pressure === "drain" ? W.nodePressure.drain : live.disk_mib && live.build_runs ? W.nodePressure.backpressure : W.nodeDisk);
export function roomPill(live: Live): PillState {
  if (lacksSpace(live)) return { text: shortage(live), tone: "waiting" };
  if (live.pressure !== "ok") return { text: W.nodePressure[live.pressure], tone: "waiting" };
  return live.disk_mib === undefined ? { text: `${S.freeSpace} ${S.notMeasured}`, tone: "neutral" } : { text: W.nodePressure.ok, tone: "done" };
}
const NODES_REFRESH_MS = 60_000;
/** A node's ordinary reports, and its silence, send no event. */
export function useFreshNodes(store: Store) {
  useEffect(() => {
    let reading = false;
    const read = () => {
      if (reading || document.visibilityState === "hidden") return;
      reading = true;
      void store.invalidate([["devices"]]).finally(() => { reading = false; });
    };
    const catchUp = () => { const at = store.receivedAt("devices"); if (at !== undefined && Date.now() - at * 1000 >= NODES_REFRESH_MS) read(); };
    catchUp();
    const timer = setInterval(read, NODES_REFRESH_MS);
    document.addEventListener("visibilitychange", catchUp);
    return () => { clearInterval(timer); document.removeEventListener("visibilitychange", catchUp); };
  }, [store]);
}
export const roomLine = (live: NonNullable<RecordNode["live"]>) => [W.memoryGb(gib(live.avail_memory_mib)), W.cpuCount(Number(live.avail_cpus.toFixed(2))), W.gpuCount(live.free_gpus.length)].join(SEP);

function NodeHealth({ row, live }: { row: DeviceRow; live?: RecordNode["live"] }) {
  const failing = row.tools.find((tool) => tool.state === "failing" && tool.failure?.kind === "no_token");
  return <SettingRow to={pageHref(`device/${row.name}`)} lead={<span class="settings-lead"><LaptopIcon /></span>} title={row.name} sub={row.connected && live ? [roomPill(live).text, roomLine(live)].join(SEP) : nodeLine(row)} testid="node-health"
    control={row.connected && failing ? <ToolSignIn machine={row.name} tool={failing} /> : row.connected === null ? undefined : <Pill text={connectionWord(row)} tone={row.connected ? "done" : "failed"} />} />;
}

export const NodesScreen = () => <SettingsShell page="nodes"><NodesPage /></SettingsShell>;

function NodesPage() {
  const { store, wide, page } = useApp(), edits = useSettingsEdits(), [joining, setJoining] = useState(false), devices = store.get("devices");
  useFreshNodes(store);
  if (!devices) return <div class="list settings nodes"><p class="empty">{store.status("devices") === "pending" ? W.loading : W.readFailed()}</p></div>;
  const rows = devicesOf(edits.settings(), devices).filter((r) => r.role === "work"), waiting = devices.nodes.filter((n) => !hasReport(n));
  const capOfRow = (name: string, fallback: number | undefined) => devices.nodes.find((node) => node.name === name)?.live?.cap ?? fallback;
  const join = (look: string) => <button type="button" class={look} disabled={edits.view?.writable === false} onClick={() => wide ? setJoining(true) : openPage("join")} data-testid="node-join">{W.nodeJoin}</button>;
  const table = (
    <ul class="rows group-card" aria-label={W.nodes}>
      <li class="node-cells node-head" aria-hidden="true"><span>{W.machine}</span><span>{W.nodeLoad}</span><span>{W.nodeAssigned}</span><span>{W.nodeState}</span></li>
      {rows.map((row) => {
        const live = devices.nodes.find((node) => node.name === row.name)?.live, cap = capOfRow(row.name, capOf(row));
        return <NodeRow key={row.name} name={row.name} load={cap === undefined ? String(row.running) : `${row.running} / ${cap}`} live={row.connected && !wide ? live : undefined} assigned={row.device.off ? W.switchOff : W.switchOn} state={nodeLine(row)} alert={row.connected === false || row.tools.some((tool) => tool.state === "failing")} />;
      })}
      {waiting.map((node) => <NodeRow key={node.name} name={node.name} state={W.nodeWaiting} />)}
    </ul>
  );
  return (
    <div class="list settings nodes" data-testid="screen-nodes">
      <ReadOnly />
      {rows.length || waiting.length ? (
        <>
          {wide ? null : <div class="node-bar">{join("text-button")}</div>}
          {wide ? <Columns slim main={<>{table}{rows.length > 0 && <Group title={S.health} testid="nodes-health">{rows.map((row) => <NodeHealth key={row.name} row={row} live={devices.nodes.find((node) => node.name === row.name)?.live} />)}</Group>}</>} aside={<Stats testid="nodes-summary" rows={[
            { name: S.running, value: rows.reduce((sum, row) => sum + row.running, 0), unit: S.unit.work },
            { name: S.limit, value: rows.reduce((sum, row) => sum + (capOfRow(row.name, capOf(row)) ?? 0), 0), unit: S.unit.work },
            { name: S.offlineNodes, value: rows.filter((row) => row.connected === false).length, unit: S.unit.node },
          ]} />} /> : table}
        </>
      ) : <div class="nodes-empty"><h2>{W.nodesEmpty}</h2>{wide ? null : join("settings-save")}</div>}
      {wide ? <HeaderEnd>{join("settings-save")}</HeaderEnd> : null}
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
  const action: FormAction | undefined = kind === "rename" ? { word: W.save, disabled: !typed || typed === node.name || busy, run: rename, testid: "node-save" }
    : kind === "keeper" ? undefined : { word: title, disabled: typed !== node.name || busy, run: confirm, testid: "node-confirm", danger: kind === "remove" };
  return (
      <NodeForm title={[node.name, title].join(SEP)} testid="node-action-sheet" step={kind} onClose={dismiss} busy={busy} error={error} action={action}>
        {kind === "rename" ? (
          <KoreanInput label={W.nodeName} value={text} onValue={setText} onEnter={rename} disabled={busy} autoFocus />
        ) : kind === "keeper" ? (
          <ul class="rows settings-sheet-list" aria-label={W.nodeKeeper}>
            {agents.map((agent) => <ChoiceRow key={agent.id} title={agent.name} chosen={agent.id === node.keeper} disabled={busy} onChoose={() => void send((s) => s.updateNode(node.name, { keeper: agent.id }), onClose)} />)}
          </ul>
        ) : (
          <>
            <p class="settings-sheet-text" data-testid="node-confirm-text">{[node.name, title].join(SEP)}</p>
            <KoreanInput label={W.nodeName} value={text} onValue={setText} onEnter={confirm} disabled={busy} autoFocus />
          </>
        )}
      </NodeForm>
  );
}

export function NodeActions({ node, locked }: { node: RecordNode; locked: boolean }) {
  const { store, wide, page } = useApp(), [local, setSheet] = useState<Sheet | null>(null);
  const sheet = wide ? local : page && Object.hasOwn(ACTION_TITLE, page) ? (local?.kind === "renewed" && page === "renew" ? local : { kind: page as ActionKind }) : null;
  const close = () => { setSheet(null); if (!wide) back(); };
  const keeper = store.get("agents")?.agents.find((a) => a.id === node.keeper)?.name ?? node.keeper;
  const act = (kind: ActionKind, word: string, label: string, testid: string) => (
    <button type="button" class={kind !== "remove" ? "text-button" : wide ? "settings-save is-danger" : "text-button settings-danger"} aria-label={label} disabled={locked} onClick={() => wide ? setSheet({ kind }) : openPage(kind)} data-testid={testid}>{word}</button>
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
