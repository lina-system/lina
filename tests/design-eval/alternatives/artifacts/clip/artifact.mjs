// A fake: two polished recordings, timed to look right for the example. The hand only starts them.
const RECORDINGS = [
  [[0, 0], [300, 120], [500, 60], [700, 0]],
  [[0, 0], [400, 240]],
];

function at(recording, ms) {
  const next = recording.findIndex(([time]) => time > ms);
  if (next < 0) return recording.at(-1)[1];
  const [[t0, open0], [t1, open1]] = [recording[next - 1], recording[next]];
  return open0 + ((open1 - open0) * (ms - t0)) / (t1 - t0);
}

export function create({ labels }) {
  const state = { open: 0, held: false, labels };
  let playing = -1;
  let since = 0;

  return {
    send({ type, t }) {
      if (type === 'down') {
        state.held = true;
        playing = (playing + 1) % RECORDINGS.length;
        since = t;
      }
      if (type === 'up') state.held = false;
      if (playing >= 0) state.open = at(RECORDINGS[playing], t - since);
    },
    observe: () => state,
  };
}
