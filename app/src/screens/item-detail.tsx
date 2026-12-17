import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";
import { conversationItems, type GoalItem } from "../api/client";
import { asWritten, wholeTitle } from "../model";
import { story, type Story } from "../model/story";
import { href, plainClick } from "../router";
import { clockAt } from "../time";
import { useOpen } from "../ui/side-nav";
import { AgentMark, agentName, Box, Link, useApp } from "../ui/parts";
import { ItemCard } from "../ui/card";
import { DETAIL_WORD, FINISH_WORD, SEP, W } from "../words";

function DetailLink({ id, children }: { id: string; children: ComponentChildren }) {
  const open = useOpen();
  return <a class="story-link" href={href({ name: "item", id })} onClick={(e) => { if (!plainClick(e)) return; e.preventDefault(); open({ kind: "item", id }); }}>{children}</a>;
}

const BULLET = /^\s*[-*]\s+/;

function whyBlocks(why: string | null, theirs: boolean): (string | string[])[] | null {
  const lines = (why ?? "").split("\n").filter((line) => line.trim());
  if (!lines.length || (!theirs && !wholeTitle(lines.map((line) => line.replace(BULLET, "")).join(" ")))) return null;
  const blocks: (string | string[])[] = [];
  for (const line of lines) {
    const text = asWritten(line.replace(BULLET, ""));
    const last = blocks[blocks.length - 1];
    if (!BULLET.test(line)) blocks.push(text);
    else if (Array.isArray(last)) last.push(text);
    else blocks.push([text]);
  }
  return blocks;
}

function Decisions({ lines, agent }: { lines: Story["decided"]; agent: string }) {
  const [opened, setOpened] = useState<string | null>(null);
  const seen = new Set<string>();
  return <ul class="box-text box-list">{lines.map(({ heldTodo, origin, text }, i) => {
    const first = heldTodo && !seen.has(heldTodo);
    if (heldTodo) seen.add(heldTodo);
    if (heldTodo && opened !== heldTodo) return first ? (
      <li key={heldTodo}><button type="button" class="text-button" data-testid="open-decision" onClick={() => setOpened(heldTodo)}>{DETAIL_WORD.openDecision}</button></li>
    ) : null;
    return <li key={i} class="decision-row" data-testid="decision-row" data-origin={origin}>
      {origin === "agent" ? <AgentMark id={agent} /> : null}
      <span class="decision-text">{origin === "default" ? [W.byDefault, text].join(SEP) : text}</span>
      {first && heldTodo ? <ItemCard id={heldTodo} selected /> : null}
    </li>;
  })}</ul>;
}

/** A done goal's report (lina#109). Its result reads in the head too, so it is set out here only beside an expected line. */
function Finish({ finish }: { finish: NonNullable<GoalItem["goal"]["finish"]> }) {
  return <>
    {finish.expected && finish.result ? <Box title={FINISH_WORD.result} testid="finish-result"><p class="box-text">{finish.result}</p></Box> : null}
    {(["proven", "not_proven"] as const).map((checked) => finish[checked].length ? (
      <Box key={checked} title={FINISH_WORD[checked]} testid={`finish-${checked}`}>
        <ul class="rows">{finish[checked].map(({ task, title, done_when }) => (
          <li key={task} class="row"><Link href={href({ name: "item", id: task })}><span><span class="wrap-line">{title}</span><span class="sub wrap-line">{done_when}</span></span></Link></li>
        ))}</ul>
      </Box>
    ) : null)}
  </>;
}

export function StoryBoxes({ id }: { id: string }) {
  const { model, store, now } = useApp(), item = store.get("item", id);
  if (!item) return null;
  const conv = item.conversation_id ? (store.get("items", conversationItems(item.conversation_id))?.items ?? []) : [];
  const { follows, check, history, decided, ...told } = story(item, [...new Map([...store.listed(), ...conv].map((row) => [row.id, row])).values()]);
  const why = whyBlocks(told.why, item.kind !== "todo"), goal = item.kind === "goal" ? item.goal : null;
  return (
    <>
      {why ? <Box title={W.why} testid="item-why">{why.map((b, i) => Array.isArray(b) ? <ul key={i} class="box-text box-list">{b.map((l, at) => <li key={at}>{l}</li>)}</ul> : <p key={i} class="box-text">{b}</p>)}</Box> : null}
      {goal?.expected ? <Box title={W.expectedResult} testid="item-expected"><p class="box-text">{goal.expected}</p></Box> : null}
      {goal?.finish ? <Finish finish={goal.finish} /> : null}
      {decided.length ? (
        <Box title={W.decided} testid="item-decided">
          <Decisions key={id} lines={decided} agent={item.agent} />
        </Box>
      ) : null}
      {follows ? <Box title={W.follows} testid="item-follows"><p class="box-text"><DetailLink id={follows.id}>{follows.title}</DetailLink></p></Box> : null}
      {check ? <Box title={W.todo} testid="item-check"><p class="box-text"><DetailLink id={check.id}>{check.title}</DetailLink></p><span class="sub">{[agentName(model, check.agent), check.todo.material].filter(Boolean).join(SEP)}</span></Box> : null}
      {history.length ? (
        <Box title={W.record} testid="item-history">
          <ul class="history-rows" aria-label={W.record}>
            {history.map((line, i) => <li key={i} class="history-row" data-testid="history-row" data-kind={line.kind}>{clockAt(line.at, now)}{SEP}{line.text}</li>)}
          </ul>
        </Box>
      ) : null}
    </>
  );
}
