import { useState } from "preact/hooks";
import type { Run } from "../api/client";
import { itemOpen } from "../model/items";
import { useActions } from "../ui/actions";
import { Box, ErrorLine } from "../ui/parts";
import { CODE_WORD, W } from "../words";
import type { RunActionProps } from "./run-actions";

const SHORT = 7;

/** The newest run that pushed shows the branch: a run queued after a hand-back has pushed nothing yet. */
const pushedBranch = (runs: readonly Run[], latest: Run) =>
  [...runs].sort((a, b) => b.attempt - a.attempt).find((r) => r.branch?.head)?.branch ?? latest.branch;

function CopyCommand({ command, label, testid }: { command: string; label: string; testid: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => void navigator.clipboard?.writeText(command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return (
    <>
      <pre class="md-code node-command" data-testid={`${testid}-command`}><code>{command}</code></pre>
      <button type="button" class="text-button" onClick={copy} data-testid={`${testid}-copy`}>{copied ? CODE_WORD.copied : label}</button>
    </>
  );
}

/** A code task's branch (lina#600): open a run's branch on the person's Mac, take it over to a branch of their own, or hand that back. */
export function BranchAction({ item, run }: RunActionProps) {
  const actions = useActions(), branch = pushedBranch(item.task.runs, run), mine = item.task.owner_branch;
  if (!branch) return null;
  const head = mine ? mine.start : branch.head;
  return (
    <Box title={W.branch} testid="run-branch">
      <p class="box-text branch-name" data-testid="branch-name">{mine ? mine.name : branch.name}</p>
      {branch.repository ? <span class="sub" data-testid="branch-repository">{branch.repository}</span> : null}
      <span class="sub" data-testid="branch-head">{head ? W.branchHead(head.slice(0, SHORT)) : W.branchNoHead}</span>
      {mine ? <span class="sub" data-testid="branch-yours">{W.branchYours}</span> : null}
      {mine?.start_command ? <CopyCommand command={mine.start_command} label={W.branchStartCopy} testid="branch-start" />
        : !mine && branch.open_command ? <CopyCommand command={branch.open_command} label={W.branchCopy} testid="branch" /> : null}
      {itemOpen(item) ? (
        <button type="button" class="text-button" disabled={actions.cardBusy(item.id)} onClick={() => void actions.moveBranch(item.id, mine ? "hand-back" : "take-over")} data-testid="branch-move">
          {mine ? W.handBack : W.takeOver}
        </button>
      ) : null}
      {mine ? <span class="sub" data-testid="branch-hand-back-note">{W.handBackAfterPush}</span> : null}
      <ErrorLine line={actions.cardError(item.id)} />
    </Box>
  );
}
