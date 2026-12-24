// Reads a supplied recording: what is permitted, and which actions it shows.

export const isTimed = ({ from, to }) => Number.isFinite(from) && Number.isFinite(to);

/** The fields the README documents, at every level. `event`, `state` and `start` stay as the artifact had them. */
export function documented({ id, artifact, permission: { by, project, from, to, withheld }, start, frames, speech }) {
  return {
    id,
    artifact,
    permission: { by, project, from, to, withheld: withheld.map((span) => ({ from: span.from, to: span.to })) },
    start,
    frames: frames.map(({ t, event, state }) => ({ t, event, state })),
    speech: speech.map((segment) => ({
      id: segment.id, speaker: segment.speaker, from: segment.from, to: segment.to, inaudible: segment.inaudible, text: segment.text,
    })),
  };
}

/** The earliest time at which something is withheld, or Infinity. A withheld span counts even if no frame marks it. */
export function hiddenFrom({ frames, permission: { from, to, withheld } }) {
  return Math.min(
    from > frames[0].t ? frames[0].t : Infinity,
    ...withheld.map((span) => span.from),
    frames.find(({ t }) => t > to)?.t ?? Infinity,
  );
}

/** Replaces everything `hides(from, to)` covers with the bare fact that something was withheld. */
function withhold(recording, hides) {
  const frames = recording.frames.map((frame) => (hides(frame.t, frame.t) ? { t: frame.t, withheld: true } : frame));
  // Words without a time cannot be shown to lie outside what is hidden, whether frames or other words mark it.
  const anyHidden = hiddenFrom(recording) < Infinity || recording.speech.some((segment) => isTimed(segment) && hides(segment.from, segment.to));
  const speech = recording.speech.map((segment) => {
    const { id, speaker, from, to } = segment;
    const hidden = isTimed(segment) ? hides(from, to) : anyHidden;
    return hidden ? { id, speaker, from, to, withheld: true } : segment;
  });
  const { start, ...rest } = recording;
  return { ...rest, ...(frames[0].withheld ? {} : { start }), frames, speech };
}

const overlaps = (span) => (from, to) => from <= span.to && to >= span.from;

/** The part of a recording its permission covers. Only `permission` is consulted, never the words or the frames. */
export function permitted(recording) {
  const { from, to, withheld } = recording.permission;
  return withhold(recording, (a, b) => a < from || b > to || withheld.some((span) => overlaps(span)(a, b)));
}

export function restricted(recording, span) {
  const permission = { ...recording.permission, withheld: [...recording.permission.withheld, span] };
  return withhold({ ...recording, permission }, overlaps(span));
}

/**
 * Every drag, from press to release. The id is the time of the press, so it still names the same action after
 * another part is withheld. An action whose release is not shown has no `to`.
 */
export function actionsOf({ frames }) {
  const actions = [];
  let current;
  for (const [i, { t, event, state, withheld }] of frames.entries()) {
    if (withheld) current = undefined;
    else if (event?.type === 'down' && state.held) {
      current = { id: `drag-${t}`, item: state.held, from: t, startedFrom: frames[i - 1].state };
      actions.push(current);
    } else if (event?.type === 'up' && current) {
      current.to = t;
      current = undefined;
    }
  }
  return actions;
}

export const framesBetween = ({ frames }, from, to) => frames.filter(({ t }) => t >= from && t <= to);

/** The frames on screen during a span: the one already showing when it began, and each one after it. */
export function framesDuring({ frames }, from, to) {
  const showing = frames.findLastIndex(({ t }) => t <= from);
  return frames.slice(Math.max(showing, 0)).filter(({ t }) => t <= to);
}
