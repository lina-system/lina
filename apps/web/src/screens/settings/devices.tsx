import { useState } from "preact/hooks";
import type { RecordNode, SettingsPatch } from "../../../../client/src/api/client";
import { CAP_MAX, CAP_MIN, capField, capOf, connectionWord, devicesOf, freeGib, grantWord, hasFacts, lacksSpace, lastSeen, lastValue, nodeStatus, reportOf, reportsNow, toolAccess, type DeviceRow } from "../../../../client/src/model/settings";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { SEP, W } from "../../../../client/src/words";
import { DriveIcon, FileIcon, LaptopIcon, NodeIcon, RetryIcon, ServerIcon } from "../../ui/icons";
import { back, openPage } from "../../router";
import { ErrorLine, Link, useApp } from "../../ui/parts";
import { NodeActions, nodeCap, roomParts, roomPill, shortage, useFreshNodes } from "../nodes";
import { Group, Lines, pageHref, Parts, Pill, type PillState, SettingRow, SwitchRow } from "../settings-parts";
import { MachineToolRow } from "./machine-tools";
import { PairSheet } from "./pair-sheet";
import { Columns, Facts, Notice } from "./parts";
import { HeaderEnd } from "./shell";
import { useCoreNow, useSettings } from "./state";

const failingTools = (row: DeviceRow) => row.tools.filter((tool) => tool.state === "failing").map((tool) => tool.name);
const deviceLink = (name: string) => <Link key={name} href={pageHref(`device/${name}`)}>{name}</Link>;
const listed = (links: readonly preact.JSX.Element[]) => (links.length ? links.flatMap((link, index) => (index ? [", ", link] : [link])) : W.empty);

function DeviceRowView({ row }: { row: DeviceRow }) {
  const { edits, locked, wide } = useSettings(), Icon = { work: LaptopIcon, files: DriveIcon, person: NodeIcon }[row.role], lead = wide ? <span class="settings-lead"><Icon /></span> : undefined;
  if (row.role === "person") return <SettingRow lead={lead} title={row.name} sub={W.statusOnly} />;
  const failing = failingTools(row), sub = [connectionWord(row), failing.length ? W.toolFailing(failing.join(", ")) : ""].filter(Boolean).join(SEP);
  return <SwitchRow to={pageHref(`device/${row.name}`)} lead={lead} title={row.name} label={W.act(row.name, W.turnOn)} sub={sub} on={row.device.off !== true} disabled={locked} onChange={(on) => edits.change(`device:${row.name}:off`, { devices: { nodes: { [row.name]: { off: on ? null : true } } } })} error={edits.error(`device:${row.name}:off`)} />;
}

function Summary({ rows }: { rows: readonly DeviceRow[] }) {
  const own = rows.filter((row) => row.role !== "person"), work = own.filter((row) => row.role === "work"), failing = own.filter((row) => failingTools(row).length);
  return <Facts title={S.summary} testid="devices-summary" rows={[
    [W.connected, listed(own.filter((row) => row.connected).map((row) => deviceLink(row.name)))],
    [W.offline, listed(own.filter((row) => row.connected === false).map((row) => deviceLink(row.name))), own.some((row) => row.connected === false)],
    [S.failedTools, failing.map((row) => `${row.name} ${failingTools(row).join(", ")}`).join(SEP) || W.empty],
    [W.concurrency, `${work.reduce((sum, row) => sum + row.running, 0)} / ${work.reduce((sum, row) => sum + capOf(row), 0)}`],
  ]} />;
}

export function DevicesPage() {
  const { settings, store, locked, wide, page } = useSettings(), devices = store.get("devices"), rows = devicesOf(settings, devices), [pairing, setPairing] = useState(false);
  const pair = (look: string) => <button type="button" class={look} disabled={locked} onClick={() => wide ? setPairing(true) : openPage("pair")} data-testid="device-pair">{S.pair}</button>;
  useFreshNodes(store);
  const groups = [{ title: W.workMachines, role: "work", testid: "devices-work" }, { title: W.fileMachines, role: "files", testid: "devices-files" }, { title: W.myDevices, role: "person", testid: "devices-mine" }];
  return (
    <>
      {wide ? <HeaderEnd>{pair("settings-save")}</HeaderEnd> : <div class="node-bar">{pair("text-button")}</div>}
      {rows.length ? <Columns
        main={groups.map(({ title, role, testid }) => {
          const own = rows.filter((r) => r.role === role);
          return own.length ? <Group key={role} title={title} testid={testid}>{own.map((row) => <DeviceRowView key={row.name} row={row} />)}</Group> : null;
        })}
        aside={!devices ? <Group title={S.summary} testid="devices-summary"><SettingRow title={store.status("devices") === "pending" ? W.loading : W.readFailed()} /></Group> : <>
          {rows.filter((row) => row.connected === false).map((row) => <Notice key={row.name} tone="error" title={`${row.name} ${W.offline}`} detail={[failingTools(row).length > 0 && W.toolFailing(failingTools(row).join(", ")), S.noNewWork].filter(Boolean).join(SEP)} to={pageHref(`device/${row.name}`)} action={S.see(row.name)} testid="devices-offline" />)}
          <Summary rows={rows} />
        </>}
      /> : <p class="empty">{store.status("devices") === "pending" ? W.loading : store.status("devices") === "ok" ? W.empty : W.readFailed()}</p>}
      <ThisDeviceGroup />
      {(wide ? pairing : page === "pair") ? <PairSheet onClose={wide ? () => setPairing(false) : back} /> : null}
    </>
  );
}

export const ThisDeviceGroup = () => {
  const { forgetDevice } = useApp();
  return forgetDevice ? <Group title={W.thisDevice} testid="settings-this-device"><li class="row settings-row"><button type="button" class="row-button settings-danger" onClick={forgetDevice} data-testid="forget-device"><Lines title={W.forgetDevice} /></button></li></Group> : null;
};

type NodeProps = { row: DeviceRow | undefined; node: RecordNode };

function Room({ row, node }: NodeProps) {
  const now = useCoreNow(), live = reportOf(row, node);
  return (
    <section class="settings-group settings-card settings-room" aria-label={S.health} data-testid="device-room">
      <span class="settings-room-icon"><ServerIcon /></span>
      <span class="lines">
        <span class="title wrap-line">{node.name}</span>
        <span class="sub wrap-line" data-testid="node-status"><Parts parts={nodeStatus(row, node, now)} /></span>
        <span class="sub wrap-line">{live ? <Parts parts={roomParts(live)} /> : `${S.room} ${S.notMeasured}`}</span>
      </span>
      {row?.connected ? <Pill {...(live && reportsNow(row, node) ? roomPill(live) : { text: W.connected, tone: "done" })} /> : null}
    </section>
  );
}

function FreeSpace({ row, node }: NodeProps) {
  const live = reportOf(row, node), present = reportsNow(row, node);
  if (live?.disk_mib === undefined) return <SettingRow title={S.freeSpace} value={S.notMeasured} />;
  const pill: PillState | undefined = lacksSpace(live) ? { text: present ? shortage(live) : W.nodeDisk, tone: "waiting" } : present ? { text: W.nodePressure.ok, tone: "done" } : undefined;
  return <SettingRow title={S.freeSpace} value={live.disk_mib === 0 ? undefined : `${freeGib(live.disk_mib)} GB`} pill={pill} />;
}

function NodeFacts({ row, node }: NodeProps) {
  const now = useCoreNow(), os = node.os && W.osWord[node.os];
  return (
    <Group title={S.measuredValues} aside={lastValue(row, node, now)} testid="node-facts">
      <SettingRow title={S.os} value={os ?? S.notChecked} />
      <SettingRow title={S.arch} value={node.arch ?? S.notChecked} />
      <SettingRow title={S.allocation} value={node.allocation ? S.allocationWord[node.allocation] : S.notChecked} />
      <SettingRow title={S.accepts} value={!os ? S.notChecked : node.osOnly ? S.onlyWork(os) : W.empty} />
      <FreeSpace row={row} node={node} />
    </Group>
  );
}

function NodePermissions({ row, node }: NodeProps) {
  const now = useCoreNow(), measured = hasFacts(node);
  return (
    <Group title={S.permissions} aside={lastValue(row, node, now)} testid="node-permissions">
      <SettingRow title={S.screenRecording} value={grantWord(node.grants?.screenRecording)} />
      <SettingRow title={S.screenControl} value={grantWord(node.grants?.accessibility)} />
      <SettingRow title={S.browser} value={grantWord(node.grants?.browser)} />
      <SettingRow title={S.toolAccess} sub={measured ? toolAccess(node) : undefined} value={measured ? undefined : S.notChecked} />
    </Group>
  );
}

export function DevicePage({ name }: { name: string }) {
  const { settings, store, locked, wide } = useSettings(), now = useCoreNow(), devices = store.get("devices"), row = devicesOf(settings, devices).find((e) => e.name === name), node = devices?.nodes.find((e) => e.name === name);
  useFreshNodes(store);
  if (row?.role === "person") return <Group label={name}><SettingRow title={name} sub={W.statusOnly} /></Group>;
  if (!row && !node) {
    if (store.status("devices") !== "ok") return <p class="empty">{store.status("devices") === "pending" ? W.loading : W.readFailed()}</p>;
    return (
      <section class="settings-missing" data-testid="device-missing">
        <span class="settings-missing-icon"><FileIcon /></span>
        <h2>{S.notFound(name)}</h2>
        <span class="settings-ask-actions">
          <button type="button" class="settings-save" onClick={() => void store.invalidate([["devices"]])}><RetryIcon />{W.retry}</button>
          <Link href={pageHref("devices")} class="text-button">{S.deviceList}</Link>
        </span>
      </section>
    );
  }
  const offline = row?.connected === false && <Notice tone="error" title={`${name} ${W.offline}`} detail={[node && lastSeen(node, now), S.noNewWork].filter(Boolean).join(SEP)} testid="device-offline" />;
  // A renewed node turns pending: the actions keep their place so the new code's sheet stays open.
  // A phone has no second column, so the node's state stands over its settings.
  const room = node && <Room row={row} node={node} />;
  return <>{wide ? null : <>{offline}{room}</>}<Columns
    main={<>
      {row ? <MachineSettings row={row} live={reportOf(row, node)} lastValue={node && lastValue(row, node, now)} /> : <Group label={name}><SettingRow title={name} sub={W.nodeWaiting} /></Group>}
      {node ? <NodePermissions row={row} node={node} /> : null}
    </>}
    aside={<>
      {wide ? offline : null}
      {node ? <NodeActions node={node} locked={locked} /> : null}
      {wide ? room : null}
      {node ? <NodeFacts row={row} node={node} /> : null}
    </>}
  /></>;
}

function MachineSettings({ row, live, lastValue }: { row: DeviceRow; live: RecordNode["live"]; lastValue?: string | null }) {
  const { edits, locked } = useSettings(), name = row.name;
  const key = (f: string) => `device:${name}:${f}`, save = (f: string, fields: SettingsPatch) => edits.change(key(f), { devices: { nodes: { [name]: fields } } }), device = row.device;
  const flag = (f: "off" | "no_repo" | "fast", title: string, on: boolean, patch: (next: boolean) => SettingsPatch) => <SwitchRow title={title} on={on} disabled={locked} onChange={(next) => save(f, patch(next))} error={edits.error(key(f))} />;
  const cap = capOf(row), capK = capField(row.role);
  return (
    <>
      <Group title={W.assignment}>
        {flag("off", W.takesWork, device.off !== true, (on) => ({ off: on ? null : true }))}
        {row.role === "work" && <SettingRow title={W.nodeLoad} value={`${row.running} / ${nodeCap(row, live)}`} testid="node-load" />}
        <li class="row settings-row has-control" data-testid="row">
          <span class="row-body"><span class="lines"><span class="title">{W.concurrency}</span></span></span>
          <span class="settings-controls settings-stepper" role="group" aria-label={W.concurrency}><button type="button" class="text-button" aria-label={W.fewer(W.concurrency)} disabled={locked || cap <= CAP_MIN} onClick={() => save(capK, { [capK]: cap - 1 })}>−</button><span class="settings-stepper-value"><strong data-testid="stepper-value">{cap}</strong><span class="sub">{S.unit.work(cap)}</span></span><button type="button" class="text-button" aria-label={W.moreOf(W.concurrency)} disabled={locked || cap >= CAP_MAX} onClick={() => save(capK, { [capK]: cap + 1 })}>+</button></span>
          <ErrorLine line={edits.error(key(capK))} />
        </li>
        {flag("no_repo", W.repoWork, device.no_repo !== true, (on) => ({ no_repo: on ? null : true }))}
        {flag("fast", W.fastMachine, device.fast === true, (on) => ({ fast: on ? true : null }))}
      </Group>
      {row.tools.length ? <Group title={W.tools} aside={lastValue}>{row.tools.map((tool) => <MachineToolRow key={`${name}/${tool.name}`} machine={name} tool={tool} />)}</Group> : null}
    </>
  );
}
