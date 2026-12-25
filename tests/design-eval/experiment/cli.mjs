// node cli.mjs <command> <project folder> [input.json] [receiver url]. The README lists the commands.
// Exit codes: 0 done, 1 the project cannot be continued as it is or the answer fails, 2 the command could not run.
import { readFileSync } from 'node:fs';
import * as account from './account.mjs';
import { tell } from './effects.mjs';
import { open } from './open.mjs';
import { checkAnswer, packet } from './packet.mjs';

const { start, tryVersion, testPremise, learn, decide, correct, propose, prefer, opine, ask, end } = account;
const steps = { start, try: tryVersion, 'test-premise': testPremise, learn, decide, correct, propose, prefer, opine, ask, end };
const show = (value, ok = true) => {
  console.log(typeof value === 'string' ? value : JSON.stringify(value, null, 2));
  process.exitCode = ok ? 0 : 1;
};
const commands = {
  ...steps,
  play: (project, session) => session.forEach(({ step, ...input }) => steps[step](project, input)),
  open(project, summary) {
    const view = open(project, { summary });
    show(view, view.blockers.length === 0);
  },
  packet: (project) => show(packet(project)),
  check(project, answer) {
    const result = checkAnswer(project, answer);
    show(result, result.passed);
  },
  tell: async (project, message, receiver) => show(await tell(project, message, receiver)),
};

const [name, project, input, receiver] = process.argv.slice(2);
try {
  if (!project || !Object.hasOwn(commands, name)) throw new Error(`usage: <${Object.keys(commands).join('|')}> <project> [input.json] [receiver]`);
  await commands[name](project, input && JSON.parse(readFileSync(input, 'utf8')), receiver);
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
