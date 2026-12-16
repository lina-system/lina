import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { join } from 'node:path';

const utf8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
const HTML_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*\.html$/;
const SYMLINK_PARENT = Symbol('symlink parent');

function fail(message) {
  throw new Error(message);
}

function decode(bytes, what) {
  try {
    return utf8.decode(bytes);
  } catch {
    fail(`${what} is not valid UTF-8`);
  }
}

function git(args, input) {
  const env = { ...process.env, GIT_NO_LAZY_FETCH: '1', GIT_NO_REPLACE_OBJECTS: '1', GIT_OPTIONAL_LOCKS: '0' };
  for (const key of [
    'GIT_DIR',
    'GIT_WORK_TREE',
    'GIT_COMMON_DIR',
    'GIT_INDEX_FILE',
    'GIT_OBJECT_DIRECTORY',
    'GIT_ALTERNATE_OBJECT_DIRECTORIES',
  ])
    delete env[key];
  return execFileSync('git', args, { env, input, maxBuffer: 1 << 30, stdio: 'pipe' });
}

function resolveCommit(ref, what) {
  if (typeof ref !== 'string' || !ref || ref.startsWith('-') || ref === 'worktree' || /\p{Cc}/u.test(ref)) {
    fail(`Invalid ${what} ref ${JSON.stringify(ref)}`);
  }
  try {
    return git(['rev-parse', '--verify', '--quiet', '--end-of-options', `${ref}^{commit}`])
      .toString()
      .trim();
  } catch {
    fail(`The ${what} ref ${JSON.stringify(ref)} is not a local commit`);
  }
}

function commitTree(sha) {
  const tree = new Map();
  for (const record of decode(git(['ls-tree', '-r', '-z', '--full-tree', sha]), 'A Git path').split('\0')) {
    if (!record) continue;
    const tab = record.indexOf('\t');
    const [mode, , oid] = record.slice(0, tab).split(' ');
    if (mode !== '160000') tree.set(record.slice(tab + 1), { mode, oid });
  }
  return tree;
}

// Match each name exactly: on a case-insensitive disk, lstat alone would let an
// untracked file stand in for a deleted tracked one.
function diskLookup(root) {
  const listings = new Map();
  return (path) => {
    let at = root;
    let stat;
    const parts = path.split('/');
    for (const [i, part] of parts.entries()) {
      if (!listings.has(at)) listings.set(at, new Set(readdirSync(at).map((name) => name.normalize('NFC'))));
      if (!listings.get(at).has(part.normalize('NFC'))) return null;
      at = join(at, part);
      stat = lstatSync(at);
      if (i === parts.length - 1) break;
      if (stat.isSymbolicLink()) return SYMLINK_PARENT;
      if (!stat.isDirectory()) return null;
    }
    return stat;
  };
}

function worktreeTree(root) {
  const tree = new Map();
  const lookup = diskLookup(root);
  for (const record of decode(git(['ls-files', '-s', '-z']), 'A Git path').split('\0')) {
    if (!record) continue;
    const tab = record.indexOf('\t');
    const [mode, , stage] = record.slice(0, tab).split(' ');
    const path = record.slice(tab + 1);
    if (stage !== '0') fail(`${path} has an unresolved merge conflict`);
    if (mode !== '160000') tree.set(path, { mode, disk: lookup(path) });
  }
  return tree;
}

function readBlobs(oids) {
  const blobs = new Map();
  if (!oids.size) return blobs;
  const out = git(['cat-file', '--batch'], [...oids].join('\n') + '\n');
  let at = 0;
  for (const oid of oids) {
    const end = out.indexOf(10, at);
    const [id, type, size] = out.subarray(at, end).toString().split(' ');
    if (id !== oid || type !== 'blob') fail(`Git blob ${oid} is not available locally`);
    blobs.set(oid, out.subarray(end + 1, end + 1 + Number(size)));
    at = end + Number(size) + 2;
  }
  return blobs;
}

function object(value, allowed, what) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail(`${what} must be an object`);
  for (const key of Object.keys(value)) {
    if (!allowed.includes(key)) fail(`${what} has an unexpected key ${JSON.stringify(key)}`);
  }
  return value;
}

function list(value = [], what) {
  if (!Array.isArray(value)) fail(`${what} must be an array`);
  return value;
}

function string(value, what) {
  if (typeof value !== 'string' || !value.isWellFormed()) fail(`${what} must be a well-formed string`);
  return value;
}

function markdown(value, what) {
  if (string(value, what).includes('\0')) fail(`${what} contains a NUL character`);
  return value;
}

function markdownPath(value) {
  if (
    typeof value !== 'string' ||
    !value.isWellFormed() ||
    !value.endsWith('.md') ||
    /[\\\p{Cc}]/u.test(value) ||
    value.split('/').some((part) => ['', '.', '..', '.git'].includes(part.toLowerCase()))
  ) {
    fail(`Unsafe Markdown path ${JSON.stringify(value)}`);
  }
  return value;
}

function readBundle(input) {
  if (input === undefined) return {};
  if (typeof input !== 'string' || !lstatSync(input).isFile())
    fail('input must be a regular JSON file, not a link');
  let bundle;
  try {
    bundle = JSON.parse(decode(readFileSync(input), 'input'));
  } catch (error) {
    fail(`Invalid input JSON: ${error.message}`);
  }
  return object(bundle, ['paths', 'aliases', 'reviews', 'translations', 'notes'], 'The bundle');
}

export async function load({ base = 'HEAD', compare, current = 'HEAD', input } = {}) {
  const root = realpathSync(process.cwd());
  if (realpathSync(git(['rev-parse', '--show-toplevel']).toString().replace(/\n$/, '')) !== root) {
    fail('Run from the root of the Git worktree');
  }

  const refs = { base: resolveCommit(base, 'base'), current: resolveCommit(current, 'current') };
  refs.compare =
    compare === undefined ? refs.base : compare === 'worktree' ? compare : resolveCommit(compare, 'compare');
  const trees = {
    base: commitTree(refs.base),
    review: refs.compare === 'worktree' ? worktreeTree(root) : commitTree(refs.compare),
    current: commitTree(refs.current),
  };
  const files = Object.fromEntries(
    Object.entries(trees).map(([version, tree]) => [
      version,
      new Set(
        [...tree]
          .filter(([, { oid, disk }]) => oid || (disk && disk !== SYMLINK_PARENT && !disk.isDirectory()))
          .map(([path]) => path),
      ),
    ]),
  );
  const tracked = new Set(Object.values(trees).flatMap((tree) => [...tree.keys()]));

  const bundle = readBundle(input);
  const paths =
    bundle.paths === undefined
      ? [...tracked].filter((path) => path.startsWith('docs/') && path.endsWith('.md')).sort()
      : list(bundle.paths, 'paths');
  if (new Set(paths).size !== paths.length) fail('paths contains a duplicate');
  for (const path of paths) {
    if (!tracked.has(markdownPath(path))) fail(`${path} is not tracked in any selected version`);
  }

  const reviews = new Map();
  for (const review of list(bundle.reviews, 'reviews')) {
    const path = markdownPath(
      object(review, ['path', 'sha256', 'text', 'group', 'scope', 'hunks'], 'A review').path,
    );
    if (!paths.includes(path)) fail(`The review for ${path} is not for a selected document`);
    if (reviews.has(path)) fail(`Duplicate review for ${path}`);
    markdown(review.text, `The review text for ${path}`);
    if (review.group !== undefined) string(review.group, `The review group for ${path}`);
    if (
      review.scope !== undefined &&
      (!review.group ||
        !/^[a-z][a-z-]{0,39}$/.test(string(review.scope, 'scope')) ||
        ['all', 'changed', 'scope', 'constructor'].includes(review.scope))
    )
      fail('Invalid review scope');
    reviews.set(path, review);
  }

  const blobs = readBlobs(
    new Set(paths.flatMap((path) => Object.values(trees).map((tree) => tree.get(path)?.oid)).filter(Boolean)),
  );
  function read(tree, path) {
    const entry = tree.get(path);
    if (!entry) return null;
    if (entry.disk === SYMLINK_PARENT) fail(`${path} is reached through a symlink`);
    if (entry.disk === null) return null;
    if (!['100644', '100755'].includes(entry.mode) || (entry.disk && !entry.disk.isFile()))
      fail(`${path} is a symlink or not a regular file`);
    return markdown(decode(entry.oid ? blobs.get(entry.oid) : readFileSync(join(root, path)), path), path);
  }

  const aliases = object(bundle.aliases === undefined ? {} : bundle.aliases, paths, 'aliases');
  const docs = paths
    .map((path) => {
      const doc = {
        path,
        file: Object.hasOwn(aliases, path) ? aliases[path] : `doc-${path.slice(0, -3).replaceAll('/', '--')}.html`,
        base: read(trees.base, path),
        review: read(trees.review, path),
        current: read(trees.current, path),
        group: '',
      };
      const review = reviews.get(path);
      if (!review) return doc;
      if (doc.base === null || createHash('sha256').update(doc.base).digest('hex') !== review.sha256) {
        fail(`The review for ${path} does not match its base text`);
      }
      files.review.add(path);
      return {
        ...doc,
        review: review.text,
        group: review.group ?? '',
        ...(review.scope && { scope: review.scope }),
        ...('hunks' in review && { hunks: review.hunks }),
      };
    })
    .filter((doc) => doc.base !== null || doc.review !== null || doc.current !== null);

  for (const note of list(bundle.notes, 'notes')) {
    const path = markdownPath(object(note, ['path', 'file', 'text'], 'A note').path);
    if (tracked.has(path) || docs.some((doc) => doc.path === path))
      fail(`The note path ${path} is already in use`);
    const text = markdown(note.text, `The note text for ${path}`);
    docs.push({ path, file: note.file, base: text, review: text, current: text, group: '', note: true });
  }

  const names = new Map();
  for (const { path, file } of docs) {
    if (typeof file !== 'string' || !HTML_NAME.test(file))
      fail(`${path} needs a safe HTML file name, got ${JSON.stringify(file)}`);
    const key = file.toLowerCase();
    if (key === 'index.html') fail(`${path} cannot use ${file}: index.html is reserved for the viewer`);
    if (names.has(key)) fail(`${names.get(key)} and ${path} would both be written to ${file}`);
    names.set(key, path);
  }

  const seen = new Set();
  const translations = list(bundle.translations, 'translations').map((entry) => {
    const { path, sha256, text } = object(entry, ['path', 'sha256', 'text'], 'A translation');
    if (!docs.some((doc) => doc.path === path))
      fail(`The translation for ${JSON.stringify(path)} is not for a selected document`);
    if (typeof sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(sha256))
      fail(`The translation for ${path} has an invalid sha256`);
    if (seen.has(`${sha256} ${path}`)) fail(`Duplicate translation for ${path} at ${sha256}`);
    seen.add(`${sha256} ${path}`);
    return { path, sha256, text: markdown(text, `The translation text for ${path}`) };
  });

  return { ...refs, docs, translations, files };
}
