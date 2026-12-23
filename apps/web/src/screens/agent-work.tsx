import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";
import { agentFinalItems, type Automation, type AutomationAction, type GoalItem } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";
import { itemLine, itemWords } from "../../../client/src/model";
import type { SideItem } from "../side";
import { dateClock } from "../../../client/src/time";
import { CardMark, useCards } from "../ui/card";
import { ActivityIcon, NoteIcon, SlidersIcon } from "../ui/icons";
import { Disclosure, useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { AUTOMATION, SEP, W } from "../../../client/src/words";
import "./agent-work.css";

function schedule(when: string) {
  const daily = /^(\d{1,2}) (\d{1,2}) \* \* \* (\S+)$/.exec(when);
  if (!daily) return when;
  const [, minute, hour, zone] = daily;
  return `${AUTOMATION.daily} ${hour.padStart(2, "0")}:${minute.padStart(2, "0")} ${zone}`;
}

function Summary({ automation, showLast = false }: { automation: Automation; showLast?: boolean }) {
  return (
    <span class="lines">
      <span class="title wrap-line">{automation.name}</span>
      <span class="sub wrap-line">{[AUTOMATION[automation.kind], AUTOMATION[automation.state]].join(SEP)}</span>
      <span class="sub wrap-line">{automation.kind === "monitor" ? automation.when : schedule(automation.when)}</span>
      {showLast && automation.fires[0] && <span class="sub">{AUTOMATION.last}{SEP}{dateClock(automation.fires[0].at)}</span>}
    </span>
  );
}

function ReadState({ status, empty }: { status: ReturnType<Store["status"]>; empty: string }) {
  const { store } = useApp();
  if (status === "failed") return <p role="alert">{W.readFailed()} <button class="text-button" onClick={() => void store.readFailed()}>{W.retry}</button></p>;
  return <p class="sub">{status === "pending" ? W.loading : status === "missing" ? W.notFound : empty}</p>;
}

function Row({ item, children }: { item: SideItem; children: ComponentChildren }) {
  const open = useOpen();
  return <li class="row"><button type="button" class="row-button" onClick={() => open(item)}>{children}<Disclosure /></button></li>;
}

function automationLine(status: ReturnType<Store["status"]>, automations: readonly Automation[]): string {
  if (status === "pending") return W.loading;
  if (status !== "ok") return W.readFailed();
  const on = automations.filter((each) => each.state === "on"), runs = on.flatMap((each) => each.next_run ?? []);
  return [on.length ? `${AUTOMATION.on} ${on.length}` : automations.length ? AUTOMATION.off : W.empty, runs.length && `${AUTOMATION.next} ${dateClock(Math.min(...runs))}`].filter(Boolean).join(SEP);
}

export function AgentWork({ agent }: { agent: string }) {
  const { model, store } = useApp(), cardFor = useCards();
  const active = model.agentGoals.find((entry) => entry.agent.id === agent)?.goals.map((line) => line.item) ?? [];
  active.sort((a, b) => Number(b.state === "running") - Number(a.state === "running") || b.since - a.since);
  const recent = agentFinalItems(agent);
  const done = (store.get("items", recent)?.items ?? [])
    .filter((item): item is GoalItem => item.kind === "goal" && item.agent === agent && item.state === "done")
    .sort((a, b) => b.since - a.since);
  const goals = [...active, ...done];
  const goalStatus = store.status("items") === "ok" ? store.status("items", recent) : store.status("items");
  return (
    <div class="agent-work">
      <section>
        <h3>{W.goals}</h3>
        <ul class="rows group-card" aria-label={W.goals}>
          {goals.map((goal) => (
            <Row key={goal.id} item={{ kind: "item", id: goal.id }}>
              <CardMark card={cardFor(goal)} />
              <span class="lines">
                <span class="title wrap-line">{goal.title}</span>
                <span class="sub wrap-line">{goal.state === "done" ? `${W.done}${SEP}${dateClock(goal.since)}` : itemWords(itemLine(model, goal))}</span>
              </span>
            </Row>
          ))}
        </ul>
        {(!goals.length || goalStatus !== "ok") && <ReadState status={goalStatus} empty={W.empty} />}
      </section>
      <section>
        <h3>{W.agentRecords}</h3>
        <ul class="rows group-card" aria-label={W.agentRecords}>
          <Row item={{ kind: "automations" }}><ActivityIcon /><span class="lines"><span class="title">{AUTOMATION.title}</span><span class="sub wrap-line">{automationLine(store.status("automations", agent), store.get("automations", agent)?.automations ?? [])}</span></span></Row>
          <Row item={{ kind: "notebook" }}><NoteIcon /><span class="lines title">{W.notebook}</span></Row>
          <Row item={{ kind: "agent-settings" }}><SlidersIcon /><span class="lines title">{W.agentSettings}</span></Row>
        </ul>
      </section>
    </div>
  );
}

export function Automations({ agent }: { agent: string }) {
  const { store } = useApp(), status = store.status("automations", agent), automations = store.get("automations", agent)?.automations ?? [];
  return (
    <div class="agent-work">
      <ul class="rows group-card" aria-label={AUTOMATION.title}>
        {automations.map((automation) => <Row key={automation.id} item={{ kind: "automation", id: automation.id }}><Summary automation={automation} showLast /></Row>)}
      </ul>
      {(!automations.length || status !== "ok") && <ReadState status={status} empty={W.empty} />}
    </div>
  );
}

/** A monitor's crossing card in a chat (MessageRef kind `monitor`): its name and the core's line, which holds the observed
 *  value inside free text and so is shown whole. A goal's thread has no sidebar: there it opens beside the agent's chat. */
export function MonitorCard({ agent, id, title, line }: { agent: string; id: string; title?: string; line: string }) {
  const side = useSideNav();
  return (
    <button type="button" class="item-card is-row monitor-card" data-testid="monitor-card" onClick={() => side.open(agent, { kind: "automation", id }, "chat")}>
      <span class="item-card-row">
        <span class="monitor-card-mark"><ActivityIcon /></span>
        <span class="item-card-text"><span class="item-card-title">{title || AUTOMATION.monitor}</span> <span class="item-card-status"><span class="one-line">{line}</span></span></span>
        <Disclosure />
      </span>
    </button>
  );
}

export function AutomationDetail({ agent, id }: { agent: string; id: string }) {
  const { store } = useApp();
  const [request, setRequest] = useState<"idle" | "pending" | "failed">("idle");
  const automation = store.get("automations", agent)?.automations.find((entry) => entry.id === id);
  const status = store.status("automations", agent);
  if (!automation || status !== "ok") return <div class="agent-work"><ReadState status={status} empty={W.notFound} /></div>;
  const toggle = automation.state === "on" ? "pause" : automation.state === "off" ? "resume" : null;
  const canRun = automation.state === "on" || automation.state === "off" || automation.state === "watching";
  async function change(action: AutomationAction) {
    setRequest("pending");
    const result = await store.write((source) => source.changeAutomation(agent, id, action), { refresh: false });
    if (result.ok || result.status === 404) await store.invalidate([["automations", agent]]);
    setRequest(result.ok ? "idle" : "failed");
  }
  return (
    <div class="agent-work" data-testid="automation-detail">
      <section class="automation-summary">
        <Summary automation={automation} />
        {automation.next_run !== null && <span class="sub">{AUTOMATION.next}{SEP}{dateClock(automation.next_run)}</span>}
        <div class="automation-actions">
          {toggle && <button type="button" class={toggle === "resume" ? "is-filled" : undefined} disabled={request === "pending"} onClick={() => void change(toggle)}>{AUTOMATION[toggle]}</button>}
          {canRun && <button type="button" disabled={request === "pending"} onClick={() => void change("run")}>{AUTOMATION.run}</button>}
        </div>
        {request === "failed" && <span role="alert">{W.writeFailed}</span>}
      </section>
      <section>
        <h3>{AUTOMATION.history}</h3>
        {automation.fires.length ? (
          <ol class="rows group-card" aria-label={AUTOMATION.history}>
            {automation.fires.map((fire) => (
              <li class="row" key={fire.turn ?? fire.slot}>
                <div class="row-body">
                  <span class="lines">
                    <span class="wrap-line">{dateClock(fire.at)}{fire.outcome && `${SEP}${AUTOMATION[fire.outcome]}`}</span>
                    {fire.outcome === "failed" && fire.reason && <span class="sub wrap-line">{fire.reason}</span>}
                    {fire.missed > 0 && <span class="sub">{AUTOMATION.missed(fire.missed)}</span>}
                  </span>
                </div>
              </li>
            ))}
          </ol>
        ) : <p class="sub">{W.empty}</p>}
      </section>
    </div>
  );
}
