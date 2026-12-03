import type { ComponentChildren } from "preact";
import { conversationItems, finalItems } from "../api/client";
import { wholeTitle } from "../model";
import { story } from "../model/story";
import { href } from "../router";
import { clockAt } from "../time";
import { openDetail } from "../ui/card";
import { agentName, Box, useApp } from "../ui/parts";
import { glossaryToolName, SEP, W } from "../words";

function DetailLink({ id, children }: { id: string; children: ComponentChildren }) {
  return (
    <a
      class="story-link"
      href={href({ name: "item", id })}
      onClick={(event) => {
        // A modified click stays the browser's, as on every other link.
        if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        openDetail(id);
      }}
    >
      {children}
    </a>
  );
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
  const { follows, check, history, ...told } = story(item, [...new Map(rows.map((row) => [row.id, row])).values()]);
  // A why with an issue reference shows no sentence, by the rule a row's line reads (lina-app#231).
  const why = wholeTitle(told.why);
  return (
    <>
      {why ? (
        <Box title={W.why} testid="item-why">
          <p class="box-text">{why}</p>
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
                {[line.at === null ? null : clockAt(line.at, now), line.text, line.worker ? glossaryToolName(line.worker) : null, line.machine].filter(Boolean).join(SEP)}
              </li>
            ))}
          </ul>
        </Box>
      ) : null}
    </>
  );
}
