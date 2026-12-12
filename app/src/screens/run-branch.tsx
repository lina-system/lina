import { useState } from "preact/hooks";
import type { Run } from "../api/client";
import { itemOpen } from "../model/items";
import { useActions } from "../ui/actions";
import { Box, ErrorLine } from "../ui/parts";
import { CODE_WORD, W } from "../words";
import type { RunActionProps } from "./run-actions";

const SHORT = 7;

/** The branch is the task's, so it reads the newest run that pushed: a run queued after a hand-back has pushed nothing yet. */
const pushedBranch = (runs: readonly Run[], latest: Run) =>
  [...runs].sort((a, b) => b.attempt - a.attempt).find((r) => r.branch?.head)?.branch ?? latest.branch;

/** A code task's branch (lina#600): copy the command that opens it on the person's Mac, take it over, or hand it back. */
export function BranchAction({ item, run }: RunActionProps) {
  const actions = useActions(), [copied, setCopied] = useState(false);
  const branch = pushedBranch(item.task.runs, run);
  if (!branch) return null;
  const holder = item.task.branch_holder, yours = holder === "owner", command = branch.open_command;
  const copy = (text: string) => void navigator.clipboard?.writeText(text).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return (
    <Box title={W.branch} testid="run-branch">
      <p class="box-text branch-name" data-testid="branch-name">{branch.name}</p>
      {branch.repository ? <span class="sub" data-testid="branch-repository">{branch.repository}</span> : null}
      <span class="sub" data-testid="branch-head">{branch.head ? W.branchHead(branch.head.slice(0, SHORT)) : W.branchNoHead}</span>
      {holder === "run" ? null : <span class="sub" data-testid="branch-yours">{yours ? W.branchYours : W.branchTaking}</span>}
      {command ? <pre class="md-code node-command" data-testid="branch-command"><code>{command}</code></pre> : null}
      <div class="branch-actions">
        {command ? <button type="button" class="text-button" onClick={() => copy(command)} data-testid="branch-copy">{copied ? CODE_WORD.copied : W.branchCopy}</button> : null}
        {itemOpen(item) && holder !== "taking" ? (
          <button type="button" class="text-button" disabled={actions.cardBusy(item.id)} onClick={() => void actions.moveBranch(item.id, yours ? "hand-back" : "take-over")} data-testid="branch-move">
            {yours ? W.handBack : W.takeOver}
          </button>
        ) : null}
      </div>
      <ErrorLine line={actions.cardError(item.id)} />
    </Box>
  );
}
