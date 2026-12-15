import { useState } from "preact/hooks";
import { agentFinalItems, type Automation, type AutomationAction, type GoalItem } from "../api/client";
import type { Store } from "../data/store";
import { itemLine, itemWords } from "../model";
import { dateClock } from "../time";
import { CardMark, useCards } from "../ui/card";
import { useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import { AUTOMATION, SEP, W } from "../words";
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

export function AgentWork({ agent }: { agent: string }) {
  const { model, store } = useApp(), open = useOpen(), cardFor = useCards();
  const active = model.agentGoals.find((entry) => entry.agent.id === agent)?.goals.map((line) => line.item) ?? [];
  active.sort((a, b) => Number(b.state === "running") - Number(a.state === "running") || b.since - a.since);
  const recent = agentFinalItems(agent);
  const done = (store.get("items", recent)?.items ?? [])
    .filter((item): item is GoalItem => item.kind === "goal" && item.agent === agent && item.state === "done")
    .sort((a, b) => b.since - a.since);
  const goals = [...active, ...done], automations = store.get("automations", agent)?.automations ?? [];
  const goalStatus = store.status("items") === "ok" ? store.status("items", recent) : store.status("items");
  const status = store.status("automations", agent);
  return (
    <div class="agent-work">
      <h3 class="section-head">{W.goals}</h3>
      <ul class="rows" aria-label={W.goals}>
        {goals.map((goal) => (
          <li key={goal.id} class="row">
            <button class="row-button" onClick={() => open({ kind: "item", id: goal.id })}>
              <CardMark card={cardFor(goal)} />
              <span class="lines">
                <span class="title wrap-line">{goal.title}</span>
                <span class="sub wrap-line">{goal.state === "done" ? `${W.done}${SEP}${dateClock(goal.since)}` : itemWords(itemLine(model, goal))}</span>
              </span>
            </button>
          </li>
        ))}
      </ul>
      {(!goals.length || goalStatus !== "ok") && <ReadState status={goalStatus} empty={W.empty} />}
      <h3 class="section-head">{AUTOMATION.title}</h3>
      <ul class="rows" aria-label={AUTOMATION.title}>
        {automations.map((automation) => (
          <li key={automation.id} class="row">
            <button class="row-button" onClick={() => open({ kind: "automation", id: automation.id })}><Summary automation={automation} showLast /></button>
          </li>
        ))}
      </ul>
      {(!automations.length || status !== "ok") && <ReadState status={status} empty={W.empty} />}
    </div>
  );
}

export function AutomationDetail({ agent, id }: { agent: string; id: string }) {
  const { store } = useApp();
  const [request, setRequest] = useState<"idle" | "pending" | "failed">("idle");
  const automation = store.get("automations", agent)?.automations.find((entry) => entry.id === id);
  const status = store.status("automations", agent);
  if (!automation || status !== "ok") return <div class="agent-work"><ReadState status={status} empty={W.notFound} /></div>;
  const toggle = automation.state === "on" ? "pause" : "resume";
  async function change(action: AutomationAction) {
    setRequest("pending");
    const result = await store.write((source) => source.changeAutomation(agent, id, action), { refresh: false });
    if (result.ok || result.status === 404) await store.invalidate([["automations", agent]]);
    setRequest(result.ok ? "idle" : "failed");
  }
  return (
    <section class="agent-work" data-testid="automation-detail">
      <div class="automation-summary">
        <Summary automation={automation} />
        {automation.next_run !== null && <span class="sub">{AUTOMATION.next}{SEP}{dateClock(automation.next_run)}</span>}
        <div class="automation-actions">
          <button class="text-button" disabled={request === "pending"} onClick={() => void change(toggle)}>{AUTOMATION[toggle]}</button>
          <button class="text-button" disabled={request === "pending"} onClick={() => void change("run")}>{AUTOMATION.run}</button>
        </div>
        {request === "failed" && <span role="alert">{W.writeFailed}</span>}
      </div>
      <h3 class="section-head">{AUTOMATION.history}</h3>
      {automation.fires.length ? (
        <ol class="rows" aria-label={AUTOMATION.history}>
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
  );
}
