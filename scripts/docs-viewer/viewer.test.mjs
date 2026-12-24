import { expect, test } from 'bun:test';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { checkedHunks, digest, status } from './changes.mjs';

const cli = fileURLToPath(new URL('build.mjs', import.meta.url));
function repository(files, check) {
  const cwd = mkdtempSync(join(tmpdir(), 'reader-'));
  const run = (cmd, ...args) => execFileSync(cmd, args, { cwd, encoding: 'utf8', stdio: 'pipe' });
  const write = (p, text) => writeFileSync(join(cwd, p), text);
  try {
    run('git', 'init', '-q');
    mkdirSync(join(cwd, 'docs'));
    for (const [p, text] of Object.entries(files)) write(p, text);
    run('git', 'add', 'docs');
    run('git', '-c', 'user.name=test', '-c', 'user.email=test@example.invalid', 'commit', '-qm', 'Example');
    check((out, bundle = {}, ...args) => {
      write('bundle.json', JSON.stringify(bundle));
      const report = JSON.parse(run(process.execPath, cli, '--out', out, '--input', 'bundle.json', ...args));
      return {
        report,
        names: readdirSync(join(cwd, out)),
        read: (name) => readFileSync(join(cwd, out, name), 'utf8'),
      };
    }, write);
  } finally {
    rmSync(cwd, { recursive: true });
  }
}

test('selected documents stay local and Markdown cannot load a resource', () => {
  const path = 'docs/a.md';
  repository(
    {
      [path]: '# A\n\n![image](picture.png)\n\n<video src="a.webm"></video>\n\n[Text](b.md)',
      'docs/b.md': 'Excluded',
    },
    (build) => {
      const site = build('site', { paths: [path] });
      expect(site.names.sort()).toEqual(['doc-docs--a.html', 'index.html', 'reader.css', 'reader.js']);
      const html = site.read('doc-docs--a.html');
      expect(html).not.toMatch(/<img|<video|href="b.md|Excluded/);
      expect(html).toContain('&lt;video');
      expect(site.report.issues).toEqual([]);
      expect(() => build('site')).toThrow();
    },
  );
});

test('a passage keeps its address after insertion and the updated translation replaces the old one', () => {
  const path = 'docs/tour.md',
    text = '# Tour\n\nA stop.\n';
  const next = '# Tour\n\nNew.\n\nA stop.\n';
  repository({ [path]: text }, (build, write) => {
    const translation = { path, sha256: digest(text), text: '# 여행\n\n정류장.' };
    const file = 'doc-docs--tour.html';
    const initial = build('first', { translations: [translation] });
    const html = initial.read(file);
    const id = html.match(/id="(p-[a-f0-9]+)"><p>A stop\./)[1];
    expect(html).toContain('data-default="ko"');
    expect(html).toContain('id="tour" class="heading-alias"');
    write(path, next);
    const stale = build('next', { translations: [translation] }, '--compare', 'worktree');
    expect(stale.report.translations.find((t) => t.version === 'review').state).toBe('stale');
    expect(stale.read(file)).not.toContain('data-mode="adopted-ko"');
    const updated = build(
      'updated',
      { translations: [{ path, sha256: digest(next), text: '# 여행\n\n신규.\n\n정류장.' }] },
      '--compare',
      'worktree',
    );
    expect(updated.read(file)).toContain('data-mode="adopted-ko"');
    expect(updated.read(file)).toContain('data-default="dev"');
    expect(updated.read(file).split('data-mode="review"')[1].split('</template>')[0]).toContain(id);
    expect(build('missing').report.translations[0].state).toBe('missing');
  });
});

test('a comparison address follows its edit after insertion and disappears with it', () => {
  const path = 'docs/tour.md';
  const base = '# Tour\n\nFirst.\n\nKept.\n\nOld.\n\nKept too.\n\nOld.\n';
  repository({ [path]: base }, (build) => {
    const ids = (out, text) => {
      const html = build(out, { reviews: [{ path, sha256: digest(base), text }] }).read('doc-docs--tour.html');
      const changes = html.split('data-mode="changes"')[1].split('</template>')[0];
      return Array.from(changes.matchAll(/<h2 id="([^"]+)"/g), (match) => match[1]);
    };
    const edited = base.replaceAll('Old.', 'New.');
    const twins = ids('twins', edited);
    expect(new Set(twins).size).toBe(2);
    const inserted = ids('inserted', edited.replace('First.', 'Changed.'));
    expect(inserted).toHaveLength(3);
    expect(inserted.slice(1)).toEqual(twins);
    expect(ids('removed', base.replace('First.', 'Changed.'))).toEqual([inserted[0]]);
    expect(twins).not.toContain(inserted[0]);
  });
});

test('a comparison address survives an edit directly beside its own', () => {
  const base = '# Tour\n\nAlpha.\n\nOld.\n\nTail.\n';
  const edits = { reworded: base.replace('Old.', 'New.'), removed: base.replace('Old.\n\n', '') };
  const neighbours = {
    above: [['Alpha.', 'Alpha two.']],
    inserted: [['Alpha.', 'Alpha.\n\nInserted.']],
    below: [['Tail.', 'Tail two.']],
    twobelow: [['Tail.', 'Inserted.\n\nTail two.']],
    around: [
      ['Alpha.', 'Alpha two.'],
      ['Tail.', 'Tail two.'],
    ],
    sametext: [['Tail.', 'New.']],
  };
  const beside = (text, changes) => changes.reduce((result, [from, to]) => result.replace(from, to), text);
  const texts = { ...edits };
  for (const [place, changes] of Object.entries(neighbours)) {
    texts[place] = beside(base, changes);
    for (const [name, edited] of Object.entries(edits)) texts[`${name}-${place}`] = beside(edited, changes);
  }
  const path = (name) => `docs/${name}.md`;
  repository(Object.fromEntries(Object.keys(texts).map((name) => [path(name), base])), (build) => {
    const reviews = Object.entries(texts).map(([name, text]) => ({ path: path(name), sha256: digest(base), text }));
    const site = build('site', { reviews });
    const changes = (name) =>
      site.read(`doc-docs--${name}.html`).split('data-mode="changes"')[1].split('</template>')[0];
    for (const name of Object.keys(edits)) {
      const link = changes(name).match(/<h2 (id="[^"]+")/)[1];
      for (const place of Object.keys(neighbours)) {
        const joined = changes(`${name}-${place}`);
        expect(joined.match(/class="change"/g)).toHaveLength(1);
        expect(joined.split(link)).toHaveLength(2);
        expect(changes(place)).not.toContain(link);
      }
    }
  });
});

test('a copied comparison address opens its own edit after the neighbours change', () => {
  const text = (...passages) => passages.join('\n\n') + '\n';
  const reworded = (line) => ({ oldStart: line, newStart: line, before: 'Old.', after: 'New.' });
  // Each case lists the base, the review when copying, the review after the rebuild, where each link lands,
  // and the declared hunks of both reviews if it has any.
  const cases = {
    additions: [
      text('A.', 'K.', 'B.', 'Tail.'),
      text('A.', 'Note.', 'K.', 'B.', 'Note.', 'Tail.'),
      text('A2.', 'Note.', 'K.', 'B.', 'Note.', 'Tail.'),
      [0, 1],
    ],
    rewordings: [
      text('Old.', 'Q.', 'K.', 'Old.', 'Tail.'),
      text('Old.', 'Q.', 'K.', 'New.', 'Tail.'),
      text('X.', 'New.', 'K.', 'New.', 'Tail.'),
      [1],
    ],
    withdrawn: [
      text('Alpha.', 'Old passage.', 'Tail.'),
      text('Al.', 'New passage.', 'Ta.'),
      text('Alpha.', 'New passage.', 'Tail.'),
      [0],
    ],
    joined: [
      text('Alpha.', 'Tail.'),
      text('Alpha.', 'Note.', 'Tail.'),
      text('Alpha two.', 'Note.', 'Tail.'),
      [0],
    ],
    sametext: [
      text('Alpha.', 'K.', 'Beta.', 'Tail.'),
      text('Alpha.', 'K.', 'Beta.', 'Note.', 'Tail.'),
      text('Note.', 'K.', 'Beta.', 'Note.', 'Tail.'),
      [1],
    ],
    declared: [
      text('Old.', 'K.', 'Old.', 'Tail.'),
      text('Old.', 'K.', 'New.', 'Tail.'),
      text('New.', 'K.', 'New.', 'Tail.'),
      [1],
      [[reworded(5)], [reworded(1), reworded(5)]],
    ],
  };
  const path = (name) => `docs/${name}.md`;
  repository(Object.fromEntries(Object.entries(cases).map(([name, [base]]) => [path(name), base])), (build) => {
    const sections = (version) => {
      const reviews = Object.entries(cases).map(([name, texts]) => ({
        path: path(name),
        sha256: digest(texts[0]),
        text: texts[version],
        hunks: texts[4]?.[version - 1],
      }));
      const site = build(`site-${version}`, { reviews });
      return (name) =>
        site
          .read(`doc-docs--${name}.html`)
          .split('data-mode="changes"')[1]
          .split('</template>')[0]
          .split('class="change"')
          .slice(1);
    };
    const copied = sections(1);
    const rebuilt = sections(2);
    for (const [name, [, , , edits]] of Object.entries(cases)) {
      const links = copied(name).map((section) => section.match(/<h2 (id="[^"]+")/)[1]);
      expect(links.map((link) => rebuilt(name).findIndex((section) => section.includes(link)))).toEqual(edits);
    }
  });
});

test('a topic collects edits from two files and links back to the translated passage', () => {
  const base = '# Guide\n\nA\nB\nC\n\nOld';
  const text = base.replace('Old', 'New');
  const paths = ['docs/guide.md', 'docs/reference.md'];
  repository(Object.fromEntries(paths.map((p) => [p, base])), (build) => {
    const site = build('site', {
      reviews: paths.map((path) => ({ path, sha256: digest(base), text, group: 'Terms' })),
      translations: [{ path: paths[0], sha256: digest(text), text: '# 안내\n\n하나\n\n새 문단' }],
    });
    expect(site.report.changes.map((d) => d.state)).toEqual(['pending', 'pending']);
    expect(site.read('index.html').match(/class="change"/g)).toHaveLength(2);
    expect(site.read('doc-docs--guide.html')).toContain('?view=adopted-ko#L5');
  });
});

test('reports missing headings and unmatched editions', () => {
  repository({ 'docs/a.md': '# Top\n\n[link](#missing)', 'docs/b.ko.md': '# 둘' }, (build) => {
    const { report } = build('site');
    expect(report.issues.join('\n')).toContain('#missing');
    expect(report.issues.join('\n')).toContain('missing edition');
    expect(() => build('unused', {}, '--check')).toThrow();
  });
});

test('only an intact change counts as applied after unrelated edits', () => {
  const base = 'Start\n\nOld\n\nEnd\n';
  const review = base.replace('Old', 'New');
  const state = (current) => status({ base, review, current });
  expect(state(review)).toBe('applied');
  expect(state(review + 'More\n')).toBe('applied');
  expect(state(base + 'More\n')).toBe('pending');
  expect(state(base.replace('Old', 'Other'))).toBe('diverged');
  expect(state(base + 'New\n')).toBe('pending');
});

test('supplied passages must account for every edit', () => {
  const doc = { path: 'docs/a.md', base: 'One\n\nTwo', review: 'New\n\nMore' };
  const hunks = [{ oldStart: 1, newStart: 1, before: 'One', after: 'New', group: 'First' }];
  expect(() => checkedHunks({ ...doc, hunks })).toThrow();
  hunks.push({ oldStart: 3, newStart: 3, before: 'Two', after: 'More', group: 'Second' });
  expect(checkedHunks({ ...doc, hunks })).toHaveLength(2);
});

test('an omitted indentation change is rejected wherever it falls', () => {
  const code = '    command',
    paragraph = 'command';
  const layouts = {
    before: (line, word) => [line, word],
    between: (line, word) => [word, line, word],
    after: (line, word) => [word, line],
  };
  for (const layout of Object.values(layouts)) {
    const check = (from, to) => {
      const base = layout(from, 'Old'),
        review = layout(to, 'New');
      const hunks = base.flatMap((before, i) =>
        before === 'Old' ? [{ oldStart: 2 * i + 1, newStart: 2 * i + 1, before, after: 'New' }] : [],
      );
      return checkedHunks({ path: 'docs/a.md', base: base.join('\n\n'), review: review.join('\n\n'), hunks });
    };
    expect(() => check(code, paragraph)).toThrow('Invalid change ranges');
    expect(() => check(paragraph, code)).toThrow('Invalid change ranges');
    expect(() => check(code, code)).not.toThrow();
  }
});

test('a supplied indentation change appears at its source line beside the other edit', () => {
  const path = 'docs/notes.md';
  const base = '    command\n\nOld';
  const hunks = [
    { oldStart: 1, newStart: 1, before: '    command', after: 'command' },
    { oldStart: 3, newStart: 3, before: 'Old', after: 'New' },
  ];
  repository({ [path]: base }, (build) => {
    const reviews = [{ path, sha256: digest(base), text: 'command\n\nNew', hunks }];
    const html = build('site', { reviews }).read('doc-docs--notes.html');
    const changes = html.split('data-mode="changes"')[1].split('</template>')[0].split('class="change"').slice(1);
    expect(changes).toHaveLength(2);
    for (const [i, line] of [1, 3].entries()) {
      expect(changes[i]).toContain(`?view=base#L${line}"`);
      expect(changes[i]).toContain(`?view=review#L${line}"`);
    }
    expect(changes[0]).toMatch(/<pre><code>command\s*<\/code><\/pre>[^]*<p>command<\/p>/);
    expect(changes[1]).toMatch(/Old[^]*New/);
  });
});

test('nested conditions, continuation paragraphs and code stay inside their parent list item', () => {
  const text =
    '1. Begin\n2. Check\n   - First\n   - Second\n\n   More context.\n\n   ```\n   sample\n   ```\n\n3. Finish';
  repository({ 'docs/list.md': text }, (build) => {
    const page = build('site').read('doc-docs--list.html').split('</template>')[0];
    expect(page.match(/<ol\b/g)).toHaveLength(1);
    expect(page).toMatch(
      /Check[\s\S]*<ul>[^]*id="L3"[^]*First[^]*Second[^]*<\/ul>[^]*More context[^]*<pre>[^]*sample[^]*<\/pre>\s*<\/li>/,
    );
    expect(page).toMatch(/id="L12"[^]*Finish/);
  });
});

test('a deeply indented item cannot take the following item’s link', () => {
  const path = 'docs/list.md';
  const base = '- Parent\n- Finish';
  repository({ [path]: base }, (build, write) => {
    const file = 'doc-docs--list.html';
    const first = build('first').read(file).split('</template>')[0];
    const id = first.match(/id="(p-[a-f0-9]+)"><span id="L2"/)[1];
    write(path, '- Parent\n    - Child\n- Finish');
    const review = build('next', {}, '--compare', 'worktree')
      .read(file)
      .split('data-mode="review"')[1]
      .split('</template>')[0];
    expect(review).toContain(`id="${id}"><span id="L3" class="line-target"></span>Finish`);
    expect(review).toContain('id="L2" class="line-target"></span>Child');
  });
});

test('every page loads the script and stylesheet for the generated site', () => {
  repository({ 'docs/a.md': '# A' }, (build) => {
    const site = build('site');
    for (const asset of ['reader.js', 'reader.css']) {
      const version = digest(site.read(asset)).slice(0, 16);
      for (const name of site.names.filter((file) => file.endsWith('.html'))) {
        expect(site.read(name)).toContain(`"${asset}?v=${version}"`);
      }
    }
  });
});

test('a named scope groups editions, folds paired English and keeps English-only changes visible', () => {
  const base = 'Old';
  const paths = ['docs/a.md', 'docs/a.ko.md', 'docs/b.md'];
  repository(
    {
      ...Object.fromEntries(paths.map((path) => [path, base])),
      'docs/start.md': '<h1 align="center">Guide</h1>\n\n## Details',
    },
    (build) => {
      const reviews = paths.map((path) => ({
        path,
        sha256: digest(base),
        text: 'New',
        group: 'Vocabulary',
        scope: 'terms',
      }));
      const html = build('site', { reviews }).read('index.html');
      expect(html).toContain('data-filter="terms" aria-pressed="false">Vocabulary <span>2</span>');
      expect(html).toContain('class="description">Guide ');
      expect(html).not.toContain(' · 비교 ');
      expect(html.match(/<details class="edition">/g)).toHaveLength(1);
      expect(html).toContain('<summary>English · docs/a.md');
      expect(html).toContain('href="doc-docs--b.html?view=changes"');
      expect(() => build('bad', { reviews: [{ ...reviews[0], scope: 'all' }] })).toThrow();
    },
  );
});

test('an edit inside a paragraph or code block opens its containing passage on both sides', () => {
  const path = 'docs/notes.md';
  const base = '# Notes\n\nFirst\nOld\nLast\n\n```\nOld\n```\n';
  const hunks = [4, 8].map((line) => ({ oldStart: line, newStart: line, before: 'Old', after: 'New' }));
  repository({ [path]: base }, (build) => {
    const reviews = [{ path, sha256: digest(base), text: base.replaceAll('Old', 'New'), hunks }];
    const html = build('site', { reviews }).read('doc-docs--notes.html');
    for (const view of ['base', 'review']) {
      const body = html.split(`data-mode="${view}"`)[1].split('</template>')[0];
      for (const line of [3, 7]) {
        expect(body).toContain(`id="L${line}"`);
        expect(html).toContain(`?view=${view}#L${line}"`);
      }
    }
  });
});

test('folder links target the index and leave document heading anchors unambiguous', () => {
  repository({ 'docs/guide.md': '# Guide\n\n## Docs\n\n[Jump](#docs)\n' }, (build) => {
    const site = build('site');
    const page = site.read('doc-docs--guide.html');
    expect(site.read('index.html')).toContain('<summary id="docs">');
    expect(page).toContain('href="index.html#docs"');
    expect(page).toContain('<h2 id="docs"');
    expect(page).not.toContain('<summary id="docs">');
  });
});
