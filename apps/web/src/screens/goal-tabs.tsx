import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";
import type { GoalItem } from "../../../client/src/api/client";
import type { Store } from "../../../client/src/data/store";
import { WORK_ONLY } from "../mode";
import { openTodos } from "../../../client/src/model/todos";
import { CardReports } from "../report/viewer";
import { ItemCard } from "../ui/card";
import { useApp } from "../ui/parts";
import { GoalViews } from "../views/view-route";
import { GOAL_TAB_WORD, W } from "../../../client/src/words";
import { GoalEvidence, GoalPlan, GoalWorkers, useGoalSteps } from "./goal-plan";
import { StoryBoxes } from "./item-detail";
import { CardResults } from "./results";

type GoalTab = keyof typeof GOAL_TAB_WORD;
const TABS = Object.keys(GOAL_TAB_WORD) as GoalTab[];
// A file or a task opened from a tab comes back to that tab.
const chosen = new WeakMap<Store, Map<string, GoalTab>>();

export function GoalTabs({ item, children }: { item: GoalItem; children: ComponentChildren }) {
  const { store } = useApp(), { records, unread } = useGoalSteps(item);
  const [tab, setTab] = useState<GoalTab>(() => chosen.get(store)?.get(item.id) ?? "steps");
  const choose = (next: GoalTab) => { chosen.set(store, (chosen.get(store) ?? new Map()).set(item.id, next)); setTab(next); };
  const onKeyDown = (event: KeyboardEvent & { currentTarget: HTMLElement }) => {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const next = (TABS.indexOf(tab) + step + TABS.length) % TABS.length;
    choose(TABS[next]);
    (event.currentTarget.children[next] as HTMLElement).focus();
  };
  const panels: Record<GoalTab, ComponentChildren> = {
    steps: <>{WORK_ONLY ? null : <GoalPlan item={item} />}<div class="goal-keeping">{children}</div><StoryBoxes id={item.id} part="steps" /></>,
    proof: <GoalEvidence item={item} />,
    workers: <GoalWorkers item={item} />,
    decisions: <>{WORK_ONLY ? null : openTodos(records).filter((todo) => todo.goal_id === item.id).map((todo) => <ItemCard key={todo.id} id={todo.id} />)}<StoryBoxes id={item.id} part="decisions" /></>,
    results: <>{WORK_ONLY ? null : <CardReports id={item.id} />}<CardResults item={item} />{WORK_ONLY ? null : <GoalViews goal={item.id} />}</>,
  };
  return <>
    <div class="goal-detail-tabs" role="tablist" onKeyDown={onKeyDown}>{TABS.map((each) => (
      <button key={each} type="button" role="tab" aria-selected={tab === each} tabIndex={tab === each ? 0 : -1} onClick={() => choose(each)}>{GOAL_TAB_WORD[each]}</button>
    ))}</div>
    {TABS.map((each) => (
      <section key={each} class="goal-detail-panel" role="tabpanel" aria-label={GOAL_TAB_WORD[each]} hidden={tab !== each} data-testid={`goal-tab-${each}`}>{panels[each]}<p class="empty">{unread ?? W.empty}</p></section>
    ))}
  </>;
}
