// Child of runner.mjs: <artifact folder> as the argument, the action on stdin, the steps on file descriptor 3.
import { readFileSync, writeSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const action = JSON.parse(readFileSync(0, 'utf8'));
const steps = [];
let error;
try {
  const { create } = await import(pathToFileURL(join(process.argv[2], 'artifact.mjs')));
  const artifact = create(action.start);
  // Copied at once: a later event must not rewrite an earlier observation.
  const observe = (t, mark) => steps.push({ t, mark, state: structuredClone(artifact.observe()) });
  observe(0, 'start');
  for (const { mark, ...event } of action.events) {
    artifact.send(event);
    observe(event.t, mark);
  }
} catch (thrown) {
  // Never empty, because whoever reads the evidence asks if there is an error.
  error = String(thrown) || 'an error without words';
}
const out = Buffer.from(JSON.stringify({ steps, error }));
for (let sent = 0; sent < out.length;) sent += writeSync(3, out, sent);
