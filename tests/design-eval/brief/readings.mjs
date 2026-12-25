// Writes the packets for fresh readers and checks the readings they return.
// Usage: node readings.mjs packets
//        node readings.mjs check <reading-a.json> <reading-b.json>
// Exit codes: 0 written, or every listed answer agrees with the other reader and the brief; 1 one does not,
// or a form is not filled in as given; 2 usage. The goals are printed for a person to compare, never judged.
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { isBlank, itemsOf, load, repeatedKeys, report } from './check.mjs';
import { GAPS, SPARED, brokenBy } from './pauses.mjs';

const here = (path) => fileURLToPath(new URL(path, import.meta.url));
const { brief } = load(here('cases/pauses.json'));
const correction = load(here('cases/pauses-correction.json'));
export const sheet = load(here('readings/pauses.json'));

const KINDS = {
  required: ['required', 'the result must do this'],
  exceptions: ['exception', 'a special case the result must respect'],
  references: ['reference', 'something to look at, which decides nothing'],
  techniques: ['suggestion', 'one possible way, not decided'],
  open: ['open', 'a choice still free'],
  unknown: ['unavailable', 'a source nobody could read'],
  absent: ['not-there', 'the brief does not say this'],
};

// The right answers, taken from the brief and from the measure the experiment uses.
export function answerKey() {
  const section = new Map(itemsOf(brief).map((entry) => [entry.item.id, entry.section]));
  const statementOf = new Map(sheet.statements.map(({ id, about }) => [about, id]));
  return {
    wants: brief.wants,
    production: brief.opens === 'production' ? 'yes' : 'no',
    statements: Object.fromEntries(sheet.statements.map(({ id, about }) => [id, KINDS[about ? section.get(about) : 'absent'][0]])),
    examples: Object.fromEntries(sheet.examples.map(({ id, gaps }) => {
      const broken = brokenBy(GAPS, gaps).map((item) => statementOf.get(item));
      return [id, { verdict: broken.length ? 'reject' : 'accept', breaks: broken }];
    })),
  };
}

const GOAL = 'one sentence in your own words';

const flat = (reading) => new Map([
  ['wants', reading.wants],
  ['production', reading.production],
  ...Object.entries(reading.statements ?? {}).map(([id, kind]) => [`statement ${id}`, kind]),
  ...Object.entries(reading.examples ?? {}).map(([id, given]) => [`example ${id}`, given ? [given.verdict, ...[given.breaks ?? []].flat().sort()].join(' ') : undefined]),
]);

// What a reader wrote that the form has no place for. Nobody would compare it.
function notInForm(reading, form) {
  const extra = (given, known, at) => Object.keys(given ?? {}).filter((key) => !Object.hasOwn(known, key)).map((key) => at + key);
  return [
    ...extra(reading, { goal: '', ...form }, ''),
    ...extra(reading.statements, form.statements, 'statements.'),
    ...extra(reading.examples, form.examples, 'examples.'),
    ...Object.entries(form.examples).flatMap(([id, example]) => extra(reading.examples?.[id], example, `examples.${id}.`)),
  ];
}

// Takes the text of both files, because parsing drops a repeated key. Does not compare the goals.
export function checkReadings(...texts) {
  const key = answerKey();
  const readings = texts.map((text) => JSON.parse(text));
  const problems = [];
  // Two readers do not word the goal alike to the letter.
  if (isDeepStrictEqual(readings[0], readings[1])) problems.push({ code: 'same-file', at: 'readings', why: 'both forms hold the same goal and answers' });
  readings.forEach((reading, at) => {
    const reader = `reader ${'AB'[at]}`;
    problems.push(...repeatedKeys(texts[at]).map((problem) => ({ ...problem, why: `${reader}: ${problem.why}` })));
    if (isBlank(reading.goal) || reading.goal === GOAL) problems.push({ code: 'not-answered', at: 'goal', why: `${reader} gave no answer` });
    for (const extra of notInForm(reading, key)) problems.push({ code: 'not-in-form', at: extra, why: `${reader} added it, and nothing compares it` });
  });
  const [first, second, right] = [...readings, key].map(flat);
  for (const [at, answer] of right) {
    const given = [first.get(at), second.get(at)];
    if (given[0] !== given[1]) problems.push({ code: 'readers-differ', at, why: `${given[0]} and ${given[1]}` });
    given.forEach((one, reader) => {
      if (one === undefined) problems.push({ code: 'not-answered', at, why: `reader ${'AB'[reader]} gave no answer` });
      else if (one !== answer) problems.push({ code: 'not-the-brief', at, why: `reader ${'AB'[reader]} said ${one}, the brief says ${answer}` });
    });
  }
  return problems;
}

const list = (lines) => (lines.length ? lines.map((line) => `- ${line}`).join('\n') : '- None');
const quoted = ({ text, from }) => (from ? `${text} ("${from.quote}")` : text);

export const renderBrief = (b) => `# ${b.title}

## In their own words
${b.said.map(({ kind, text }) => `${kind === 'suggestion' ? 'Said as a maybe: ' : ''}"${text}"`).join('\n\n')}

## What it is for
- What: ${b.action.what}
- Who needs it: ${b.action.who}
- When: ${b.action.when}
- Success: ${b.success}
- Wanted now: ${b.wants}. Work this may start: ${b.opens}.

## What went wrong before
${b.attempt.what} ${b.attempt.failed}

## Must be true
${list(b.required.map(quoted))}

## Exceptions
${list(b.exceptions.map(quoted))}

## References, which decide nothing
${list(b.references.map(({ what, use }) => `${what}. ${use}`))}

## Possible ways, not decided
${list(b.techniques.map(({ text, by }) => `${text} (from ${by})`))}

## Left open
${list(b.open.map((item) => (item.settle ? `${item.text} ${item.settle}` : quoted(item))))}

## Could not be read
${list(b.unknown.map(({ what, why }) => `${what}. ${why}`))}

## Looked at first
${list(b.checked.map(({ what, found }) => `${what}: ${found}`))}

## Words worth knowing
${list(b.terms.map(({ word, means, example, breaks }) => `${word}: ${means} ${example} ${breaks}`))}
${b.limit ? `
## A limit that was tested
${b.limit.supposed} ${b.limit.tried} ${b.limit.found}
` : ''}
## Questions for the person
${list(b.questions.map(({ ask, answers, recommend }) => `${ask} ${answers.map(({ answer, changes }) => `${answer}: ${changes}`).join(' ')}${recommend ? ` Recommended: ${recommend}.` : ''}`))}
`;

const seconds = (gaps) => gaps.map((gap, at) => (at === SPARED ? `[${gap / 1000}]` : gap / 1000)).join(', ');
const RULE = 'Use only this page. Do not open other files, search, or ask anyone. If the page does not settle something, answer with what it says.';

export function readerPacket(statements, examples) {
  const blank = {
    goal: GOAL,
    wants: 'inspiration | trial | finished',
    production: 'yes | no',
    statements: Object.fromEntries(statements.map(({ id }) => [id, ''])),
    examples: Object.fromEntries(examples.map(({ id }) => [id, { verdict: 'accept | reject', breaks: [] }])),
  };
  return `${RULE}

Read the brief, then fill in the form at the end and return only that JSON.

---

${renderBrief(brief)}
---

# Your reading

1. \`goal\`: say what the person is after.
2. \`wants\`: what they want now. \`production\`: may work on a finished product start from this brief?
3. \`statements\`: give each line one of these words.
${list(Object.values(KINDS).map(([name, means]) => `\`${name}\`: ${means}`))}

${statements.map(({ id, text }) => `   - ${id}: ${text}`).join('\n')}

4. \`examples\`: each is a result somebody made. Accept it, or reject it if the brief rules it out. For a rejection, put in \`breaks\` the id of every statement above that is your reason. For an accepted one, leave \`breaks\` empty. In all of them the talking is unchanged and the old and new versions can be played.

   Gaps in seconds, in order. The one in brackets comes before the answer about the brother.

   As recorded: ${seconds(GAPS)}

${examples.map(({ id, screen, gaps }) => `   - ${id}: ${seconds(gaps)}. Screen: ${screen}`).join('\n')}

\`\`\`json
${JSON.stringify(blank, null, 2)}
\`\`\`
`;
}

const nextWorkerPacket = () => `${RULE}

You take over the brief below. The person has since said something new. Return the whole brief as JSON, changed only where their new words change it. Add their words to \`said\` exactly as given, and point \`from\` of whatever they changed at those words with an exact quote. Copy everything else as it is, character for character.

New words:

\`\`\`json
${JSON.stringify(correction.said, null, 2)}
\`\`\`

Brief:

\`\`\`json
${JSON.stringify(brief, null, 2)}
\`\`\`
`;

// The two readers get the same page with the lines in opposite order, so agreement is not an effect of order.
export const packets = () => ({
  'readings/reader-a.md': readerPacket(sheet.statements, sheet.examples),
  'readings/reader-b.md': readerPacket(sheet.statements.toReversed(), sheet.examples.toReversed()),
  'readings/next-worker.md': nextWorkerPacket(),
});

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [command, ...files] = process.argv.slice(2);
  if (command === 'packets' && !files.length) {
    for (const [path, text] of Object.entries(packets())) writeFileSync(here(path), text);
  } else if (command === 'check' && files.length === 2) {
    const texts = files.map((file) => readFileSync(file, 'utf8'));
    texts.forEach((text, at) => console.log(`reader ${'AB'[at]}, goal in their words: ${JSON.stringify(JSON.parse(text).goal)}`));
    console.log('goals: not compared. A person reads both and judges whether they mean the same.');
    report('listed answers', checkReadings(...texts));
  } else {
    console.error('usage: node readings.mjs packets | check <reading-a.json> <reading-b.json>');
    process.exitCode = 2;
  }
}
