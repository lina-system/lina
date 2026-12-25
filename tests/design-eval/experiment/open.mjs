// What a fresh session sees first. It reads and replays, and writes nothing.
import { chosen, readAccount, replayChosen, stopChanged } from './account.mjs';
import { stateOf } from './links.mjs';
import { standing } from './standing.mjs';

const countsOf = ({ corrections, attempts, experiment }) =>
  ({ corrections: corrections.length, decisions: experiment.decisions.length, attempts: attempts.length });

/** A summary is a note about the account at one moment. It is reported on, and nothing is ever taken from it. */
function dateSummary(record, { asOf, says }) {
  const now = countsOf(record);
  const behind = Object.keys(now).filter((key) => !(asOf?.[key] >= now[key]));
  const ahead = Object.keys(now).some((key) => asOf?.[key] > now[key]);
  return {
    says,
    state: ahead ? 'not-from-this-account' : behind.length ? 'stale' : 'current',
    missed: { corrections: record.corrections.slice(asOf?.corrections ?? 0), decisions: record.experiment.decisions.slice(asOf?.decisions ?? 0) },
  };
}

function attemptView({ state, kind, version, revision, premise, hypothesis, changed, inputs, reference, expected, learned, next, cases, holds }, index, rows) {
  const row = rows.find(({ attempt }) => attempt === index);
  return {
    state: state === 'started' ? 'stopped' : state,
    kind, version, revision, premise, hypothesis, changed, inputs, reference, expected,
    checks: row ? { wrong: row.wrong, proxies: row.proxies, unmet: row.unmet, against: row.against } : cases && { cases, holds },
    surprise: row ? row.wrong?.length !== expected.wrong : undefined,
    learned, next,
  };
}

export function open(project, { summary } = {}) {
  const record = readAccount(project);
  const { experiment } = record;
  const { rows, best, ...stand } = standing(record);
  const { decision, version } = chosen(record);
  const { blockers, ...replay } = replayChosen(project, record);
  return {
    asOf: countsOf(record),
    direction: experiment.direction,
    outcome: experiment.outcome,
    links: experiment.links.map((link) => ({ ...link, state: stateOf(project, link) })),
    versions: experiment.versions.map((link) => ({ ...link, state: stateOf(project, link) })),
    corrections: record.corrections,
    choices: record.choices.map(({ id, kind, says, correction }) => ({ id, kind, says, correction })),
    superseded: record.superseded.map(({ id, says, supersededBy }) => ({ id, says, supersededBy })),
    chosen: { ...version, decision, replay },
    decisions: experiment.decisions,
    rejected: experiment.decisions.filter(({ rejects, drops }) => rejects || drops),
    premises: experiment.premises,
    attempts: record.attempts.map((attempt, index) => attemptView(attempt, index, rows)),
    baseline: rows[0],
    stop: experiment.stop,
    standing: { ...stand, best: { version: best.version, wrong: best.wrong, unmet: best.unmet }, ended: experiment.end },
    preferences: record.preferences,
    judgements: experiment.judgements,
    questions: experiment.questions,
    // A process that died while sending cannot know whether it arrived.
    effects: experiment.effects.map((effect) => ({ ...effect, state: effect.state === 'sending' ? 'unknown' : effect.state })),
    summary: summary && dateSummary(record, summary),
    blockers: [...blockers, ...(stopChanged(record) ? ['the stop condition was changed after an attempt'] : [])],
  };
}
