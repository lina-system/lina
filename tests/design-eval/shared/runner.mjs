// Runs one action on an artifact and returns what was observed after every event.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readdirSync, readFileSync } from 'node:fs';
import { join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const CHILD = fileURLToPath(new URL('./run-artifact.mjs', import.meta.url));
const sha256 = (text) => createHash('sha256').update(text).digest('hex');

export const digest = (value) => sha256(JSON.stringify(value));

/** The content hash of every file in the artifact folder. A linked file counts by its content; a linked folder is refused. */
export function revisionOf(dir) {
  const files = readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((entry) => !entry.isDirectory())
    .map((entry) => relative(dir, join(entry.parentPath, entry.name)).split(sep).join('/'))
    .sort();
  return digest(files.map((file) => [file, sha256(readFileSync(join(dir, file)))]));
}

/**
 * Evidence of one replay. A child process per run, so an edited module is never served from the import cache.
 * What the artifact prints goes to stderr; the steps come back on a pipe of their own.
 * An artifact that throws keeps the steps seen before it did; one that hangs or kills its process throws here.
 */
export function capture(dir, action) {
  const revision = revisionOf(dir);
  const run = spawnSync(process.execPath, [CHILD, resolve(dir)], {
    input: JSON.stringify(action), encoding: 'utf8', timeout: 20_000, maxBuffer: 64 * 1024 * 1024,
    stdio: ['pipe', 2, 2, 'pipe'],
  });
  if (run.error) throw run.error;
  if (run.status !== 0) throw new Error(`the replay ended early (${run.signal ?? `exit ${run.status}`})`);
  return { kind: 'replay', revision, action: digest(action), ...JSON.parse(run.output[3]) };
}
