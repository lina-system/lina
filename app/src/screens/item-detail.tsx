import type { ComponentChildren } from "preact";
import { conversationItems, finalItems } from "../api/client";
import { asWritten, wholeTitle } from "../model";
import { story } from "../model/story";
import { href } from "../router";
import { clockAt } from "../time";
import { useOpen } from "../ui/side-nav";
import { AgentMark, agentName, Box, useApp } from "../ui/parts";
import { SEP, W } from "../words";

function DetailLink({ id, children }: { id: string; children: ComponentChildren }) {
  const open = useOpen();
  return (
    <a
      class="story-link"
      href={href({ name: "item", id })}
      onClick={(event) => {
        // A modified click stays the browser's, as on every other link.
        if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        open({ kind: "item", id });
      }}
    >
      {children}
    </a>
  );
}

const BULLET = /^\s*[-*]\s+/;

/**
 * A why's lines as drawn (lina-app#407): a run of bullet lines (`- `, `* `) as one list, any other line as text. A
 * to-do's reason is the agent's and shows or not as one sentence, by the rule a row's line reads (wholeTitle,
 * lina-app#231); a goal's purpose and a task's purpose are the person's words and show as written (lina-app#441, lina-app#489).
 */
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

/** An item's story under its head: the why, what it follows, the to-do to check, then the history in time order. */
export function StoryBoxes({ id }: { id: string }) {
  const { model, store, now } = useApp();
  const item = store.get("item", id);
  if (!item) return null;
  // The lists' rows and the item's whole conversation: an earlier task or a to-do older than the lists' final page.
  const conversation = item.conversation_id ? (store.get("items", conversationItems(item.conversation_id))?.items ?? []) : [];
  const rows = [...(store.get("items")?.items ?? []), ...(store.get("items", finalItems())?.items ?? []), ...conversation];
  // A row in both lists counts once.
  const { follows, check, history, decided, ...told } = story(item, [...new Map(rows.map((row) => [row.id, row])).values()]);
  const why = whyBlocks(told.why, item.kind !== "todo");
  return (
    <>
      {why ? (
        <Box title={W.why} testid="item-why">
          {why.map((block, index) =>
            Array.isArray(block) ? (
              <ul key={index} class="box-text box-list">
                {block.map((line, at) => (
                  <li key={at}>{line}</li>
                ))}
              </ul>
            ) : (
              <p key={index} class="box-text">
                {block}
              </p>
            ),
          )}
        </Box>
      ) : null}
      {decided.length ? (
        <Box title={W.decided} testid="item-decided">
          <ul class="box-text box-list">
            {decided.map((line, index) => (
              <li key={index} class="decision-row" data-testid="decision-row" data-origin={line.origin}>
                {line.origin === "agent" ? <AgentMark id={item.agent} /> : null}
                <span class="decision-text">{line.origin === "default" ? [W.byDefault, line.text].join(SEP) : line.text}</span>
              </li>
            ))}
          </ul>
        </Box>
      ) : null}
      {follows ? (
        <Box title={W.follows} testid="item-follows">
          <p class="box-text">
            <DetailLink id={follows.id}>{follows.title}</DetailLink>
          </p>
        </Box>
      ) : null}
      {check ? (
        <Box title={W.todo} testid="item-check">
          <p class="box-text">
            <DetailLink id={check.id}>{check.title}</DetailLink>
          </p>
          <span class="sub">{[agentName(model, check.agent), check.todo.material].filter(Boolean).join(SEP)}</span>
        </Box>
      ) : null}
      {history.length ? (
        <Box title={W.record} testid="item-history">
          <ul class="history-rows" aria-label={W.record}>
            {history.map((line, index) => (
              <li key={index} class="history-row one-line" data-testid="history-row" data-kind={line.kind}>
                {[line.at === null ? null : clockAt(line.at, now), line.text].filter(Boolean).join(SEP).replace(/(?<!\.)\.$/, "")}
              </li>
            ))}
          </ul>
        </Box>
      ) : null}
    </>
  );
}
