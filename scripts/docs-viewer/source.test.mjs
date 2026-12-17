import { afterEach, beforeEach, expect, test } from 'bun:test';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  renameSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { load } from './source.mjs';

const home = process.cwd();
const hash = (text) => createHash('sha256').update(text).digest('hex');
let scratch, repo;

const git = (...args) =>
  execFileSync('git', args, {
    cwd: repo,
    encoding: 'utf8',
    stdio: 'pipe',
    env: { ...process.env, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' },
  }).trim();
function write(path, text) {
  mkdirSync(dirname(join(repo, path)), { recursive: true });
  writeFileSync(join(repo, path), text);
}
function commit(files = {}) {
  for (const [path, text] of Object.entries(files)) write(path, text);
  git('add', '-A');
  git('-c', 'user.name=test', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'fixture');
  return git('rev-parse', 'HEAD');
}
function bundle(value) {
  const input = join(scratch, 'bundle.json');
  writeFileSync(input, typeof value === 'string' ? value : JSON.stringify(value));
  return input;
}
const texts = (result) => Object.fromEntries(result.docs.map((d) => [d.path, [d.base, d.review, d.current]]));

beforeEach(() => {
  scratch = realpathSync(mkdtempSync(join(tmpdir(), 'docs-source-')));
  repo = join(scratch, 'repo');
  mkdirSync(repo);
  git('init', '-q');
  process.chdir(repo);
});
afterEach(() => {
  process.chdir(home);
  rmSync(scratch, { recursive: true, force: true });
});

test('defaults to exact text of tracked Markdown under docs', async () => {
  const sha = commit({
    'docs/a.md': '\ufeffA\r\nno newline',
    'docs/sub/b.md': 'B\n',
    'README.md': 'root',
    'docs/api.yaml': 'x',
  });
  write('docs/untracked.md', 'no');
  const result = await load();
  expect(result).toEqual({
    base: sha,
    compare: sha,
    current: sha,
    translations: [],
    docs: [
      {
        path: 'docs/a.md',
        file: 'doc-docs--a.html',
        base: '\ufeffA\r\nno newline',
        review: '\ufeffA\r\nno newline',
        current: '\ufeffA\r\nno newline',
        group: '',
      },
      {
        path: 'docs/sub/b.md',
        file: 'doc-docs--sub--b.html',
        base: 'B\n',
        review: 'B\n',
        current: 'B\n',
        group: '',
      },
    ],
    files: Object.fromEntries(
      ['base', 'review', 'current'].map((v) => [
        v,
        new Set(['README.md', 'docs/a.md', 'docs/api.yaml', 'docs/sub/b.md']),
      ]),
    ),
  });
});

test('reads base, compare and current from their own commits', async () => {
  const first = commit({ 'docs/a.md': 'one' });
  const second = commit({ 'docs/a.md': 'two', 'docs/new.md': 'new' });
  const third = commit({ 'docs/a.md': 'three' });
  git('tag', 'first', first);
  write('docs/a.md', 'dirty');
  const result = await load({ base: 'first', compare: second.slice(0, 12) });
  expect([result.base, result.compare, result.current]).toEqual([first, second, third]);
  expect(texts(result)).toEqual({ 'docs/a.md': ['one', 'two', 'three'], 'docs/new.md': [null, 'new', 'new'] });
  expect(result.files.base.has('docs/new.md')).toBe(false);
});

test('worktree covers staged adds, deletes, moves and edits, but not untracked files', async () => {
  commit({
    'docs/edit.md': 'old',
    'docs/rm.md': 'rm',
    'docs/gone.md': 'gone',
    'docs/from.md': 'move',
    'docs/Case.md': 'tracked',
  });
  write('docs/add.md', 'add');
  git('add', 'docs/add.md');
  git('rm', '-q', 'docs/rm.md');
  git('mv', 'docs/from.md', 'docs/to.md');
  write('docs/edit.md', 'unstaged');
  unlinkSync('docs/gone.md');
  unlinkSync('docs/Case.md');
  write('docs/case.md', 'untracked, same name on a case-insensitive disk');
  write('docs/loose.md', 'untracked');
  const result = await load({ compare: 'worktree' });
  expect(result.compare).toBe('worktree');
  expect(texts(result)).toEqual({
    'docs/Case.md': ['tracked', null, 'tracked'],
    'docs/add.md': [null, 'add', null],
    'docs/edit.md': ['old', 'unstaged', 'old'],
    'docs/from.md': ['move', null, 'move'],
    'docs/gone.md': ['gone', null, 'gone'],
    'docs/rm.md': ['rm', null, 'rm'],
    'docs/to.md': [null, 'move', null],
  });
  expect(result.files.review).toEqual(new Set(['docs/add.md', 'docs/edit.md', 'docs/to.md']));
});

test('bundle selects paths and supplies aliases, reviews, translations and notes', async () => {
  commit({ 'README.md': 'root', 'docs/a.md': 'base 한글', 'docs/hidden.md': 'not selected' });
  const hunks = [{ anything: 'passes through' }];
  const translations = [
    { path: 'docs/a.md', sha256: hash('base 한글'), text: 'one' },
    { path: 'docs/a.md', sha256: hash('proposed'), text: 'two' },
  ];
  const result = await load({
    input: bundle({
      paths: ['docs/a.md', 'README.md'],
      aliases: { 'README.md': 'readme.html' },
      reviews: [{ path: 'docs/a.md', sha256: hash('base 한글'), text: 'proposed', group: 'Wording', hunks }],
      translations,
      notes: [{ path: 'notes/start.md', file: 'start.html', text: 'Read me' }],
    }),
  });
  expect(result.docs).toEqual([
    {
      path: 'docs/a.md',
      file: 'doc-docs--a.html',
      base: 'base 한글',
      review: 'proposed',
      current: 'base 한글',
      group: 'Wording',
      hunks,
    },
    { path: 'README.md', file: 'readme.html', base: 'root', review: 'root', current: 'root', group: '' },
    {
      path: 'notes/start.md',
      file: 'start.html',
      base: 'Read me',
      review: 'Read me',
      current: 'Read me',
      group: '',
      note: true,
    },
  ]);
  expect(result.translations).toEqual(translations);
});

test('a review overlays compare text and stays bound to the base', async () => {
  const first = commit({ 'docs/a.md': 'base', 'docs/b.md': 'b' });
  commit({ 'docs/a.md': 'later', 'docs/b.md': 'b later' });
  const review = (sha256) => bundle({ reviews: [{ path: 'docs/a.md', sha256, text: 'proposed' }] });
  const result = await load({ base: first, compare: 'HEAD', input: review(hash('base')) });
  expect(texts(result)).toEqual({
    'docs/a.md': ['base', 'proposed', 'later'],
    'docs/b.md': ['b', 'b later', 'b later'],
  });
  await expect(load({ base: first, compare: 'HEAD', input: review(hash('later')) })).rejects.toThrow(
    'does not match its base',
  );
});

test('invalid bundles fail closed', async () => {
  commit({ 'docs/a.md': 'a', 'docs/b.md': 'b', 'README.md': 'root' });
  writeFileSync(join(scratch, 'outside.md'), 'outside');
  const sha256 = hash('a');
  const review = { path: 'docs/a.md', sha256, text: 'x' };
  const translation = { path: 'docs/a.md', sha256, text: 'x' };
  const note = { path: 'notes/n.md', file: 'n.html', text: 'x' };
  const invalid = [
    'not json',
    [],
    { extra: 1 },
    { paths: null },
    { reviews: null },
    { aliases: [] },
    { paths: ['../outside.md'] },
    { paths: [join(scratch, 'outside.md')] },
    { paths: ['docs/../README.md'] },
    { paths: ['.git/x.md'] },
    { paths: ['docs/missing.md'] },
    { paths: ['docs/a.md', 'docs/a.md'] },
    { aliases: { 'docs/a.md': '../a.html' } },
    { aliases: { 'docs/a.md': 'a.js' } },
    { aliases: { 'docs/a.md': 'same.html', 'docs/b.md': 'SAME.html' } },
    { aliases: { 'docs/a.md': 'doc-docs--b.html' } },
    { aliases: { 'README.md': 'r.html' } },
    { reviews: [review, review] },
    { reviews: [{ ...review, path: 'README.md' }] },
    { reviews: [{ ...review, sha256: 'nope' }] },
    { reviews: [{ ...review, text: 1 }] },
    { reviews: [{ ...review, group: 1 }] },
    { reviews: [{ ...review, extra: 1 }] },
    { translations: [translation, translation] },
    { translations: [{ ...translation, path: 'README.md' }] },
    { translations: [{ ...translation, sha256: 'short' }] },
    { translations: [{ ...translation, text: null }] },
    { notes: [{ ...note, path: 'README.md' }] },
    { notes: [{ ...note, path: '../n.md' }] },
    { notes: [{ ...note, file: '../n.html' }] },
    { notes: [{ ...note, file: 'doc-docs--a.html' }] },
    { notes: [note, { ...note, file: 'other.html' }] },
    { notes: [{ ...note, text: '\ud800' }] },
  ];
  for (const value of invalid) {
    const error = await load({ input: bundle(value) }).then(
      () => null,
      (e) => e,
    );
    expect({ value, rejected: error instanceof Error }).toEqual({ value, rejected: true });
  }
  symlinkSync(bundle({}), join(scratch, 'link.json'));
  await expect(load({ input: join(scratch, 'link.json') })).rejects.toThrow('not a link');
}, 30_000);

test('default file names that collide are refused until aliased', async () => {
  commit({ 'docs/a--b.md': 'one', 'docs/a/b.md': 'two' });
  await expect(load()).rejects.toThrow('would both be written');
  const result = await load({ input: bundle({ aliases: { 'docs/a/b.md': 'nested.html' } }) });
  expect(result.docs.map((d) => d.file).sort()).toEqual(['doc-docs--a--b.html', 'nested.html']);
});

test('refs cannot act as Git options or name the worktree as a commit', async () => {
  commit({ 'docs/a.md': 'a' });
  const target = join(scratch, 'written');
  for (const options of [
    { base: `--output=${target}` },
    { compare: '-q' },
    { current: '--all' },
    { base: 'worktree' },
    { current: 'worktree' },
    { base: 'missing' },
  ]) {
    await expect(load(options)).rejects.toThrow(/ref/);
  }
  expect(existsSync(target)).toBe(false);
});

test('symlinked documents and symlinked parents are never followed', async () => {
  commit({ 'docs/a.md': 'a', 'docs/sub/b.md': 'b' });
  const outside = join(scratch, 'outside');
  renameSync('docs/sub', outside);
  writeFileSync(join(outside, 'b.md'), 'outside the repository');
  symlinkSync(outside, 'docs/sub');
  await expect(load({ compare: 'worktree' })).rejects.toThrow('through a symlink');
  unlinkSync('docs/sub');
  write('docs/sub/b.md', 'b');
  unlinkSync('docs/a.md');
  symlinkSync(join(outside, 'b.md'), 'docs/a.md');
  await expect(load({ compare: 'worktree' })).rejects.toThrow('symlink or not a regular file');
  commit();
  await expect(load()).rejects.toThrow('symlink or not a regular file');
});

test('requires the worktree root and valid UTF-8', async () => {
  commit({ 'docs/a.md': Buffer.from([0xff, 0xfe, 0xff]) });
  await expect(load()).rejects.toThrow('not valid UTF-8');
  process.chdir(join(repo, 'docs'));
  await expect(load()).rejects.toThrow('root of the Git worktree');
});

test('index.html is reserved for the viewer, in any case', async () => {
  commit({ 'docs/a.md': 'a' });
  for (const file of ['index.html', 'INDEX.html', 'Index.html']) {
    await expect(load({ input: bundle({ aliases: { 'docs/a.md': file } }) })).rejects.toThrow('reserved');
    await expect(load({ input: bundle({ notes: [{ path: 'notes/n.md', file, text: 'x' }] }) })).rejects.toThrow(
      'reserved',
    );
  }
});

test('Markdown with an embedded NUL is refused, whether supplied or read', async () => {
  commit({ 'docs/a.md': 'a' });
  const text = 'before\0after',
    sha256 = hash('a');
  for (const value of [
    { reviews: [{ path: 'docs/a.md', sha256, text }] },
    { translations: [{ path: 'docs/a.md', sha256, text }] },
    { notes: [{ path: 'notes/n.md', file: 'n.html', text }] },
  ])
    await expect(load({ input: bundle(value) })).rejects.toThrow('NUL');
  write('docs/a.md', text);
  await expect(load({ compare: 'worktree' })).rejects.toThrow('NUL');
  commit();
  await expect(load()).rejects.toThrow('NUL');
});
