import type { RefObject } from "preact";
import { useLayoutEffect, useRef, useState } from "preact/hooks";
import type { Item } from "../../../client/src/api/client";
import { itemLine, itemWords, localDay } from "../../../client/src/model";
import { ownTodo, workState } from "../../../client/src/model/items";
import { heldQuestion } from "../../../client/src/model/todos";
import { clock, clockAt, dayLabel } from "../../../client/src/time";
import { SEP, THREAD_WORD, W } from "../../../client/src/words";
import { useCards } from "../ui/card";
import { CheckIcon, TargetIcon } from "../ui/icons";
import { AgentMark, agentName, ErrorLine, useApp } from "../ui/parts";
import { useOpen } from "../ui/side-nav";
import { useTurnWord } from "./talk";
import "./agent-activity.css";

function weekStart(now: number): number {
  const day = new Date(now * 1000);
  day.setHours(0, 0, 0, 0);
  day.setDate(day.getDate() - ((day.getDay() + 6) % 7));
  return day.getTime() / 1000;
}

// What the agent finished or asked. Its open goals stand in the card above, and a worker's task stays under its goal.
const isRecord = (item: Item, agent: string) =>
  item.agent === agent && (item.kind === "goal" ? item.state === "done" : item.kind === "todo" && !ownTodo(item) && !heldQuestion(item));

const MARK = { done: "done", in_progress: "active", planned: "pending", waiting: "pending", stopped: "pending" } as const;

function Records({ rows, scope, period }: { rows: readonly Item[]; scope: "week" | "all"; period: RefObject<HTMLElement | null> }) {
  const { model, store } = useApp(), cardFor = useCards(), open = useOpen();
  const [reading, setReading] = useState(false), [failed, setFailed] = useState(false);
  const from = scope === "week" ? weekStart(model.now) : 0, shown = rows.filter((item) => item.since >= from);
  // The finished list is read a page at a time, newest first, so a week is whole once a read row is older than it.
  const more = model.todoList.finished.more && (store.final()?.items ?? []).every((item) => item.since >= from);
  const list = useRef<HTMLOListElement>(null), button = useRef<HTMLButtonElement>(null), before = useRef<readonly string[]>([]);
  const held = button.current !== null && button.current === document.activeElement;
  const readMore = async () => {
    if (reading) return;
    before.current = [...model.items.values()].filter((item) => isRecord(item, item.agent)).map((item) => item.id);
    setReading(true); setFailed(false);
    const read = await store.readMoreFinal();
    setReading(false); setFailed(!read);
  };
  // The last page takes the button away. Its focus goes to the first record that is new since the press, or to the chosen period.
  useLayoutEffect(() => {
    if (more || !held) return;
    const added = shown.findIndex((item) => !before.current.includes(item.id));
    (list.current?.querySelectorAll<HTMLElement>(".activity-record")[added] ?? period.current?.querySelector<HTMLElement>("[aria-pressed=true]"))?.focus();
  }, [more]);
  return (
    <section class="activity-records" data-testid="side-records">
      <h4>{scope === "week" ? W.weekRecords : W.allRecords}</h4>
      {shown.length ? (
        <ol ref={list}>
          {shown.map((item) => {
            const card = cardFor(item), mark = MARK[workState(item.state)];
            return (
              <li key={item.id} class={`is-${mark}`} data-testid="side-record" data-id={item.id}>
                <time class="activity-clock" dateTime={new Date(item.since * 1000).toISOString()}>{clock(item.since)}</time>
                <span class="activity-mark" aria-hidden="true">{mark === "done" ? <CheckIcon /> : null}</span>
                <button type="button" class="activity-record" onClick={() => open({ kind: "item", id: item.id })}>
                  <strong>{card.title}</strong>
                  <span>{[dayLabel(localDay(item.since)), itemWords(itemLine(model, item)), card.status].filter(Boolean).join(SEP)}</span>
                </button>
              </li>
            );
          })}
        </ol>
      ) : more ? null : <p>{W.empty}</p>}
      {more ? <button ref={button} type="button" class="text-button" aria-busy={reading} onClick={() => void readMore()}>{reading ? W.loading : W.readMore}</button> : null}
      {failed ? <ErrorLine line={W.readFailed(W.record)} /> : null}
    </section>
  );
}

export function Activity({ agent }: { agent: string }) {
  const { model, store } = useApp(), cardFor = useCards(), open = useOpen(), turn = useTurnWord(agent), name = agentName(model, agent);
  const [scope, setScope] = useState<"week" | "all">("week");
  const goals = model.agentGoals.find((entry) => entry.agent.id === agent)?.goals ?? [];
  const read = Boolean(store.get("items") && store.final());
  const rows = [...model.items.values()].filter((item) => isRecord(item, agent)).sort((a, b) => b.since - a.since);
  // Once shown for an agent the period stays, also when the last page turns out to hold nothing of that agent.
  const period = useRef<HTMLDivElement>(null), datedAgent = useRef<string | null>(null);
  if (read && (rows.length > 0 || model.todoList.finished.more)) datedAgent.current = agent;
  const dated = read && datedAgent.current === agent;
  return (
    <section class="side-activity" data-testid="side-activity">
      {name ? (
        <div class="activity-head">
          <AgentMark id={agent} />
          <h3>{W.activityOf(name)}</h3>
          {dated ? (
            <div ref={period} class="activity-scope" role="group" aria-label={W.period}>
              {(["week", "all"] as const).map((kind) => <button key={kind} type="button" aria-pressed={scope === kind} onClick={() => setScope(kind)}>{kind === "week" ? W.dueWeek : THREAD_WORD.all}</button>)}
            </div>
          ) : null}
        </div>
      ) : null}
      {turn ? <p class="side-turn" data-testid="side-turn">{turn}</p> : null}
      {goals.length ? (
        <ul class="activity-goals" aria-label={W.goals}>
          {goals.map(({ id, title, item }) => {
            const status = item.state === "stopped" ? null : cardFor(item).status;
            return (
              <li key={id} data-testid="side-goal" data-id={id}>
                <button type="button" class="activity-goal" onClick={() => open({ kind: "item", id })}>
                  <AgentMark id={agent} />
                  <span class="activity-text">
                    <span class="activity-who"><strong>{name}</strong> {item.state === "running" ? W.goalRunning : [W.goals, itemWords(itemLine(model, item))].join(SEP)}</span>
                    <span class="activity-target"><TargetIcon /><span class="title">{title}</span><span class="activity-when">{clockAt(item.since, model.now)}</span></span>
                    {status ? <span class="activity-latest">{status}</span> : null}
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      ) : null}
      {dated ? <Records rows={rows} scope={scope} period={period} /> : null}
      {read ? (goals.length || dated ? null : <p class="activity-state">{W.empty}</p>)
        : store.unread("items") ? <p class="activity-state" role="alert">{store.offline ? W.offline : W.readFailed()} <button type="button" class="text-button" onClick={() => void store.readFailed()}>{W.retry}</button></p>
          : <p class="activity-state">{W.loading}</p>}
    </section>
  );
}
