// Runs independent trials together and dependent ones in their stated order.

/**
 * A trial with `after` starts when that earlier trial has finished, and builds on the values it used.
 * At most `limit` trials run at once. Returns the results by id.
 */
export async function runInOrder(trials, run, limit) {
  const started = new Map();
  const waiting = [];
  let running = 0;

  async function limited(work) {
    if (running === limit) await new Promise((resolve) => waiting.push(resolve));
    else running += 1;
    try {
      return await work();
    } finally {
      // A waiting trial takes over this place, so the count stays.
      if (waiting.length) waiting.shift()();
      else running -= 1;
    }
  }

  async function start({ id, after, set = {}, ...trial }) {
    const values = { ...(after && (await started.get(after)).values), ...set };
    return { id, after, values, ...(await limited(() => run({ id, values, ...trial }))) };
  }

  for (const { id, after } of trials) {
    if (started.has(id)) throw new Error(`two trials are called "${id}"`);
    if (after && !started.has(after)) throw new Error(`"${id}" comes after "${after}", which is not listed before it`);
    started.set(id, undefined);
  }
  for (const trial of trials) started.set(trial.id, start(trial));
  return new Map((await Promise.all(started.values())).map((result) => [result.id, result]));
}
