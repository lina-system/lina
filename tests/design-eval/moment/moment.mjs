// Connects one spoken comment to an action, and keeps what happened, was said, is inferred and is open apart.
import { actionsOf, framesBetween, framesDuring, hiddenFrom, isTimed } from './recording.mjs';

/**
 * Which action a comment is about: `inferred` when the recording leaves one answer, `open` when it does not.
 * The words are never searched for a clue, and being the first, last or nearest action is not one.
 */
function link(recording, comment) {
  const actions = actionsOf(recording);
  const open = (says, candidates) => ({ open: { about: 'action', says, candidates: candidates.map(({ id }) => id) } });
  if (comment.withheld) return open('The comment is withheld.', []);
  if (comment.inaudible) return open('The comment cannot be heard.', []);
  if (!isTimed(comment)) return open('The comment has no time.', actions);

  const candidates = actions.filter(({ from }) => from <= comment.to);
  if (candidates.length === 0) return open('No action had begun when this was said.', []);
  if (hiddenFrom(recording) <= comment.to) {
    return open('An earlier part is withheld, and may hold the action.', candidates);
  }

  const pointedAt = new Set(framesDuring(recording, comment.from, comment.to).flatMap(({ state }) => state.over ?? []));
  const matching = pointedAt.size === 0 ? candidates
    : pointedAt.size === 1 ? candidates.filter(({ item }) => pointedAt.has(item)) : [];
  if (matching.length !== 1) {
    return open(pointedAt.size === 0 ? 'Nothing was pointed at, and several actions fit.'
      : `What was pointed at (${[...pointedAt].join(', ')}) does not single out one action.`, candidates);
  }
  const [action] = matching;
  if (action.to === undefined) return open('The action has no recorded end.', candidates);
  return {
    inferred: {
      about: 'action', action: action.id,
      because: pointedAt.size === 1 ? `The pointer was on ${action.item} while this was said.` : 'It is the only action so far.',
      // Milliseconds from the end of the action to the start of the words; negative when they overlap.
      spokenAfter: comment.from - action.to,
    },
  };
}

function select(recording, { id, from, to }) {
  const actions = actionsOf(recording);
  // From the end of the action before to the start of the one after, so the way in and the aftermath are both there.
  const before = actions.findLast((action) => action.to < from)?.to ?? recording.frames[0].t;
  const after = actions.find((action) => action.from > to)?.from ?? recording.frames.at(-1).t;
  return { action: id, from, to, frames: framesBetween(recording, from, to),
    context: { from: before, to: after, frames: framesBetween(recording, before, after) } };
}

/** The moment as the recording shows it now. Nothing here is saved, so withholding a part hides it here as well. */
export function describe(recording, { comment: id, reading, decision }) {
  const comment = recording.speech.find((segment) => segment.id === id);
  const { inferred, open } = link(recording, comment);
  const actions = actionsOf(recording);
  const chosen = decision ? { id: decision.action, from: decision.from, to: decision.to }
    : inferred && actions.find((action) => action.id === inferred.action);
  const selected = chosen && select(recording, chosen);
  const span = selected ? { from: selected.context.from, to: isTimed(comment) ? Math.max(selected.context.to, comment.to) : selected.context.to } : comment;
  const around = recording.speech.filter((segment) => segment !== comment && segment.from <= span.to && segment.to >= span.from);
  return {
    happened: { actions, selected },
    said: { comment, around },
    inferred: [...(inferred ? [inferred] : []), ...(reading ? [{ about: 'judgement', ...reading }] : [])],
    open: [
      ...(open && !decision ? [open] : []),
      ...(reading ? [] : [{ about: 'judgement', says: 'Nobody has read the comment as good or bad.' }]),
      ...[comment, ...around].filter(({ inaudible }) => inaudible)
        .map(({ id: segment, from, to }) => ({ about: 'words', says: 'This part cannot be heard.', segment, from, to })),
    ],
  };
}
