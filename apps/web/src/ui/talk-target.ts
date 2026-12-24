import { useEffect, useState } from "preact/hooks";
import type { TalkRequest } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";

// What the chat's one write field sends its next message to, besides the agent itself (lina#800). Only the person's
// quote of a goal's card in the chat sets it: nothing the chat shows, the goal open in the panel, a source quoted into
// the field or a new question, moves it. One target
// at a time, for one message; a refused send keeps it, and nothing turns it into another target.
/** `listed`: the agent was among those who may use the file when it was chosen. */
export type GoalSourceResult = { kind: "failed" } | { kind: "ready"; selection: NonNullable<TalkRequest["goal_source"]>; listed: boolean };
export type TalkTarget = { readonly kind: "goal"; readonly id: string; readonly source?: { kind: "reading"; result: Promise<GoalSourceResult>; read?: GoalSourceResult } | GoalSourceResult };

type Targets = { readonly by: Map<string, TalkTarget>; readonly heard: Set<() => void> };
const stores = new WeakMap<Store, Targets>();

function targetsOf(store: Store): Targets {
  let targets = stores.get(store);
  if (!targets) stores.set(store, (targets = { by: new Map(), heard: new Set() }));
  return targets;
}

export function setTalkTarget(store: Store, agent: string, target: TalkTarget | null): void {
  const targets = targetsOf(store);
  if (target) targets.by.set(agent, target); else targets.by.delete(agent);
  if (target?.source?.kind === "reading") {
    const reading = target.source;
    void reading.result.then(source => {
      reading.read = source;
      if (targets.by.get(agent) === target) setTalkTarget(store, agent, { ...target, source });
    });
  }
  for (const tell of targets.heard) tell();
}

export const talkTarget = (store: Store, agent: string): TalkTarget | null => targetsOf(store).by.get(agent) ?? null;

export const clearTalkTargets = (store: Store) => stores.delete(store);

export function useTalkTarget(store: Store, agent: string): TalkTarget | null {
  const [, redraw] = useState(0);
  useEffect(() => {
    const { heard } = targetsOf(store), tell = () => redraw((n) => n + 1);
    heard.add(tell);
    return () => { heard.delete(tell); };
  }, [store]);
  return talkTarget(store, agent);
}
