// Temporary tuning and replay of the same input. The page and the Node trials share this; nothing here is saved.

/** The current values of an artifact's controls, starting from the values it ships with. */
export function tuning(controls = {}) {
  const shipped = Object.fromEntries(Object.entries(controls).map(([name, { value }]) => [name, value]));
  let values = shipped;
  return {
    get values() { return { ...values }; },
    set(name, value) {
      if (!Object.hasOwn(controls, name)) throw new Error(`there is no control "${name}"`);
      const { min, max } = controls[name];
      if (!(value >= min && value <= max)) throw new RangeError(`${name} goes from ${min} to ${max}, not ${value}`);
      values = { ...values, [name]: value };
    },
    reset() { values = shipped; },
  };
}

/** Sends one input to every artifact, and replays all input so far on an artifact whose controls change. */
export function session(artifacts, start) {
  const events = [];
  const runs = new Map(artifacts.map(({ id, create, controls }) => [id, { create, tuning: tuning(controls) }]));

  // Without the mark, as the shared runner sends it.
  function step(run, { mark, ...event }) {
    // Its own copy: an artifact that changes the event must not change it for the others or for a replay.
    run.artifact.send(structuredClone(event));
    run.trace.push({ t: event.t, state: structuredClone(run.artifact.observe()) });
  }
  function replay(run) {
    run.artifact = run.create(structuredClone(start), run.tuning.values);
    run.trace = [{ t: 0, state: structuredClone(run.artifact.observe()) }];
    for (const event of events) step(run, event);
  }
  for (const run of runs.values()) replay(run);

  return {
    trace: (id) => runs.get(id).trace,
    values: (id) => runs.get(id).tuning.values,
    send(event) {
      events.push(event);
      for (const run of runs.values()) step(run, event);
    },
    /** Starts every artifact again from the same data, with these events as the input so far. */
    load(input) {
      events.splice(0, events.length, ...input);
      for (const run of runs.values()) replay(run);
    },
    tune(id, name, value) {
      runs.get(id).tuning.set(name, value);
      replay(runs.get(id));
    },
    reset(id) {
      runs.get(id).tuning.reset();
      replay(runs.get(id));
    },
  };
}
