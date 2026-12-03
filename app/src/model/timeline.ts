import type { ItemDetail } from "../api/client";

/**
 * The owner's answer to an item's decision once it is answered: the newest comment of kind `answer` made at or after
 * the question (lina-app#153). Null while the decision is open, or when its answer is not among the comments.
 */
export function answerOf(detail: Pick<ItemDetail, "decision" | "comments">): { readonly at: number; readonly text: string } | null {
  const decision = detail.decision;
  if (!decision?.answered) return null;
  const answers = detail.comments.filter((comment) => comment.kind === "answer" && (decision.cid ? comment.cid === decision.cid : comment.at >= (decision.at ?? 0)));
  const answer = answers.sort((a, b) => b.at - a.at)[0];
  return answer ? { at: answer.at, text: answer.text } : null;
}

/** A text a folded line holds, to open as written (lina-app#241): when (if known), who wrote it (none for a record row) and all of it. */
export interface HeldText {
  readonly at: number | null;
  readonly by: string | null;
  readonly text: string;
}
