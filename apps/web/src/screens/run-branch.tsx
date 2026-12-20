import { Fragment } from "preact";
import { useState } from "preact/hooks";
import type { Run } from "../../../client/src/api/client";
import { isImeEvent } from "../korean-input";
import { itemOpen } from "../../../client/src/model/items";
import { useActions } from "../ui/actions";
import { Box, ErrorLine } from "../ui/parts";
import { CODE_WORD, W } from "../../../client/src/words";
import type { RunActionProps } from "./run-actions";

const SHORT = 7, COMMIT = /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/;
const LIVE: readonly Run["state"][] = ["queued", "running", "checking", "unverified"];

/** The newest run that pushed shows the branch: a run queued after a hand-back has pushed nothing yet. */
const pushedBranch = (runs: readonly Run[], latest: Run) =>
  [...runs].sort((a, b) => b.attempt - a.attempt).find((r) => r.branch?.head)?.branch ?? latest.branch;

function CopyCommand({ command, label, testid }: { command: string; label: string; testid: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => void navigator.clipboard?.writeText(command).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1500); });
  return (
    <>
      {/* Each word wraps whole, so an option such as --detach never splits at its hyphen; only a word wider than the line breaks. */}
      <pre class="md-code node-command branch-command" data-testid={`${testid}-command`}><code>{command.split(" ").map((word, i) => <Fragment key={i}>{i ? " " : ""}<span class="command-word">{word}</span></Fragment>)}</code></pre>
      <button type="button" class="text-button" onClick={copy} data-testid={`${testid}-copy`}>{copied ? CODE_WORD.copied : label}</button>
    </>
  );
}

/**
 * A code task's branch (lina#600): open a run's branch on the person's Mac, take it over to a branch of their own, or
 * hand that back at the commit they pushed it at. While the run of a hand-back looks for that commit, the branch is theirs.
 */
export function BranchAction({ item, run }: RunActionProps) {
  const actions = useActions(), [handed, setHanded] = useState(""), branch = pushedBranch(item.task.runs, run), mine = item.task.owner_branch;
  if (!branch) return null;
  const head = mine ? mine.start : branch.head, looking = mine !== null && LIVE.includes(run.state), commit = handed.trim();
  const open = itemOpen(item), busy = actions.cardBusy(item.id), valid = !busy && COMMIT.test(commit);
  return (
    <Box title={W.branch} testid="run-branch">
      <p class="box-text branch-name" data-testid="branch-name">{mine ? mine.name : branch.name}</p>
      {branch.repository ? <span class="sub branch-line" data-testid="branch-repository">{branch.repository}</span> : null}
      <span class="sub branch-line" data-testid="branch-head">{head ? W.branchHead(head.slice(0, SHORT)) : W.branchNoHead}</span>
      {mine?.unconfirmed ? <span class="sub branch-line" data-testid="branch-unconfirmed">{W.branchUnconfirmed(mine.unconfirmed.slice(0, SHORT))}</span> : null}
      {mine ? <span class="sub branch-line" data-testid="branch-yours">{looking ? W.handingBack : W.branchYours}</span> : null}
      {mine?.start_command ? <CopyCommand command={mine.start_command} label={W.branchStartCopy} testid="branch-start" />
        : !mine && branch.open_command ? <CopyCommand command={branch.open_command} label={W.branchCopy} testid="branch" /> : null}
      {open && !mine ? (
        <button type="button" class="text-button" disabled={busy} onClick={() => void actions.takeOver(item.id)} data-testid="branch-move">{W.takeOver}</button>
      ) : null}
      {open && mine && !looking ? (
        <>
          {/* Two wrapping lines show a pasted 40 or 64 digit id whole, its first and last digits both in view. */}
          <label class="branch-commit">
            <span class="sub">{W.handBackCommit}</span>
            <textarea rows={2} value={handed} autoComplete="off" autoCapitalize="none" spellcheck={false} disabled={busy} data-testid="branch-hand-back-commit"
              onInput={(e) => setHanded(e.currentTarget.value)}
              onKeyDown={(e) => { if (isImeEvent(e)) return; if (e.key === "Enter") { e.preventDefault(); if (valid) void actions.handBack(item.id, commit); } }} />
          </label>
          <button type="button" class="text-button" disabled={!valid} onClick={() => void actions.handBack(item.id, commit)} data-testid="branch-move">{W.handBack}</button>
        </>
      ) : null}
      <ErrorLine line={actions.cardError(item.id)} />
    </Box>
  );
}
