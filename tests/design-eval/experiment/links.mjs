// Links from an account to the originals in its project: a path and the revision it had, never the content.
import { createHash } from 'node:crypto';
import { readFileSync, realpathSync, statSync } from 'node:fs';
import { isAbsolute, relative, resolve, sep } from 'node:path';
import { revisionOf } from '../shared/runner.mjs';

const inside = (root, path) => {
  const way = relative(root, path);
  return way !== '..' && !way.startsWith(`..${sep}`) && !isAbsolute(way);
};

const PROBLEMS = { ENOENT: 'missing', ENOTDIR: 'missing', EACCES: 'no-access', EPERM: 'no-access' };

/** What the link points at now. Reading uses the caller's own file permissions. */
function look(project, path) {
  if (!inside(resolve(project), resolve(project, path))) return { state: 'outside' };
  try {
    const real = realpathSync(resolve(project, path));
    if (!inside(realpathSync(project), real)) return { state: 'outside' };
    return { revision: statSync(real).isDirectory() ? revisionOf(real)
      : createHash('sha256').update(readFileSync(real)).digest('hex') };
  } catch (error) {
    if (!Object.hasOwn(PROBLEMS, error.code)) throw error;
    return { state: PROBLEMS[error.code] };
  }
}

export function linkTo(project, path) {
  const { state, revision } = look(project, path);
  if (state) throw new Error(`cannot link "${path}": ${state}`);
  return { path, revision };
}

/** `current`, `changed`, `missing`, `no-access` or `outside` (the project). */
export function stateOf(project, { path, revision }) {
  const now = look(project, path);
  return now.state ?? (now.revision === revision ? 'current' : 'changed');
}
