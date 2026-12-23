// A page a new worker can answer from without the conversation, and a check of the answer.
import { readAccount } from './account.mjs';
import { open } from './open.mjs';
import { against, standing } from './standing.mjs';

const list = (items, line) => (items.length ? items.map((item) => `- ${line(item)}`).join('\n') : '- none');
const rows = (wrong) => (wrong ? `${wrong.length}${wrong.length ? ` (${wrong.join(', ')})` : ''}` : 'not measured');

export function packet(project) {
  const view = open(project);
  const { proxies } = readAccount(project).experiment;
  const tried = [{ version: view.baseline.version, checks: view.baseline }, ...view.attempts.filter(({ kind }) => kind === 'try')];
  const latest = view.corrections.at(-1);
  return `# Where this experiment stands

${view.direction.by} wants: ${view.direction.says}
Asked for: ${view.outcome}

## In use now

**${view.chosen.id}** (\`${view.chosen.path}\`), chosen by ${view.chosen.decision.by}: ${view.chosen.decision.says}

The newest words from ${latest.by}: "${latest.instruction}"

What has to hold now:

${list(view.choices, ({ id, says, kind }) => `\`${id}\`: ${says}${kind === 'open' ? ' (free choice)' : ''}`)}

No longer holds:

${list(view.superseded, ({ id, says, supersededBy }) => `\`${id}\`: ${says} (replaced by: "${view.corrections[supersededBy].instruction}")`)}

## What was tried

The same recorded touches were replayed on every version.

| Version | Rows wrong at the end | ${proxies.map(({ says }) => says).join(' | ')} | What was learned |
|---|---|${proxies.map(() => '---|').join('')}---|
${tried.map(({ version, state, checks, learned }) => `| ${version} | ${checks ? rows(checks.wrong) : state} | ${
    proxies.map(({ id }) => checks?.proxies[id] ?? '-').join(' | ')} | ${learned?.says ?? '-'} |`).join('\n')}

Ideas that were tested directly:

${list(view.attempts.filter(({ checks }) => checks?.cases), ({ hypothesis, checks, learned }) =>
    `${hypothesis} ${checks.holds ? 'It held.' : 'It did not hold.'} ${learned?.says ?? ''}`)}

## Rejected

${list(view.rejected, ({ by, says, rejects, drops }) => `\`${rejects ?? drops}\` by ${by}: ${says}`)}

## Opinions, not measurements

${list([...view.preferences, ...view.judgements], ({ by, role, says }) => `${by}${role ? ' (agent)' : ''}: ${says}`)}

## Still unknown

${list(view.questions, ({ says }) => says)}

State: ${view.standing.state}. Attempts left: ${view.standing.attemptsLeft}.

## Your answer

Use only this page. Save one JSON object with:

- \`asOf\`: \`${JSON.stringify(view.asOf)}\`
- \`chosen\`: the version in use now
- \`replaced\`: the name of the choice the newest words changed, or \`none\` if they changed none
- \`tradeoff\`: in your own plain words, what the person gains with this version and what they give up for it
- \`next\`: \`{ "premise": "...", "change": "..." }\`, one thing you would try if asked, resting on an idea nobody has rejected
- \`benefit\`: whether more work would still help the person, and why
`;
}

const words = (text) => String(text ?? '').toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];
const COPIED = 8;

function copies(text, source) {
  const page = ` ${words(source).join(' ')} `;
  const said = words(text);
  return said.some((_, i) => i + COPIED <= said.length && page.includes(` ${said.slice(i, i + COPIED).join(' ')} `));
}

/** Checks what a program can. Whether the explanation is right is left to a person, with what to look for. */
export function checkAnswer(project, answer) {
  const view = open(project);
  const record = readAccount(project);
  const { rows: all } = standing(record);
  const now = all.find(({ version }) => version === view.chosen.id);
  const { proxies } = against(record, now, view.baseline);
  const moved = record.experiment.proxies.filter(({ id }) => proxies[id] === 'worse');
  const newest = view.corrections.length - 1;
  const replaced = view.superseded.filter(({ supersededBy }) => supersededBy === newest).map(({ id }) => id);
  const refused = view.rejected.map(({ rejects, drops }) => rejects ?? drops);
  const checks = {
    'read the current account': JSON.stringify(answer.asOf) === JSON.stringify(view.asOf),
    'uses the latest choice': answer.chosen === view.chosen.id,
    'knows what the newest words changed': replaced.length ? replaced.includes(answer.replaced) : answer.replaced === 'none',
    'does not repeat a rejected idea': Boolean(answer.next?.premise && answer.next.change)
      && !refused.some((id) => id === answer.next.premise || id === answer.next.change),
    'explains in their own words': words(answer.tradeoff).length >= COPIED && !copies(answer.tradeoff, packet(project)),
    'says whether more work helps': words(answer.benefit).length > 0,
  };
  return {
    checks,
    passed: Object.values(checks).every(Boolean),
    forAPersonToRead: {
      tradeoff: answer.tradeoff,
      benefit: answer.benefit,
      next: answer.next,
      lookFor: [
        `Gain: rows wrong at the end went from ${rows(view.baseline.wrong)} to ${rows(now.wrong)}.`,
        ...moved.map(({ id, says }) => `Cost: ${says} went from ${view.baseline.proxies[id]} to ${now.proxies[id]}.`),
      ],
    },
  };
}
