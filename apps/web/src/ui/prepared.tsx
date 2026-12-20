import type { TodoItem } from "../../../client/src/api/client";
import { WORK_ONLY } from "../mode";
import { assignedOther, preparedFile } from "../../../client/src/model/items";
import { href } from "../router";
import { ago } from "../../../client/src/time";
import { SEP, W } from "../../../client/src/words";
import { agentName, Box, Link, useApp } from "./parts";

/**
 * What the to-do's assigned agent prepared for the person (lina#60). Nothing when the to-do has neither field. `box` is
 * the detail screen, which also says when the record was written, and by whom once it is no longer the assigned agent.
 */
export function PreparedLines({ item, class: className, box = false }: { item: TodoItem; class: string; box?: boolean }) {
  const { model, now } = useApp(), assigned = agentName(model, assignedOther(item)), { prepared } = item.todo;
  if (!assigned && !prepared) return null;
  const file = prepared && preparedFile(prepared.results, WORK_ONLY);
  const lines = (
    <div class={className} data-testid="prepared">
      {assigned ? <p class="sub" data-testid="prepared-agent">{W.preparer(assigned)}</p> : null}
      {prepared ? <p class="prepared-line">{prepared.line}</p> : null}
      {prepared?.needs ? <p data-testid="prepared-needs">{W.needs(prepared.needs)}</p> : null}
      {file ? <p>{file.route ? <Link href={href(file.route)} class="prepared-file">{file.name}</Link> : file.name}</p> : null}
      {prepared && box ? <p class="sub">{[prepared.by !== item.todo.assignedAgent && agentName(model, prepared.by), ago(now - prepared.at)].filter(Boolean).join(SEP)}</p> : null}
    </div>
  );
  return box ? <Box title={W.prepared} testid="item-prepared">{lines}</Box> : lines;
}
