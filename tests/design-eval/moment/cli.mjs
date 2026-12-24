// node cli.mjs record <artifact folder> <recording.json>      make the invented recording
// node cli.mjs <command> <project.json> <project> <person> ...  act as that person in that project
// Exit codes: 0 done, 1 not reproduced, 2 refused or could not run.
import { readFileSync, writeFileSync } from 'node:fs';
import { inventRecording } from './invented.mjs';
import * as project from './project.mjs';

const json = (file) => JSON.parse(readFileSync(file, 'utf8'));
const commands = {
  start: ['', project.start],
  supply: ['<recording.json>', (file, session, recording) => project.supply(file, session, json(recording))],
  note: ['<note.json>', (file, session, request) => project.note(file, session, json(request))],
  list: ['', project.list],
  find: ['<moment>', project.find],
  decide: ['<moment> <action> <words>', (file, session, id, action, says) => project.decide(file, session, id, { action, says })],
  'hand-over': ['<moment> <artifact folder> <request.json>', (file, session, id, dir, request) => {
    const result = project.handOver(file, session, id, dir, json(request));
    process.exitCode = result.reproduced ? 0 : 1;
    return result;
  }],
  grant: ['<person>', project.grant],
  revoke: ['<person>', project.revoke],
  restrict: ['<recording> <from ms> <to ms>', (file, session, id, from, to) =>
    project.restrict(file, session, id, { from: Number(from), to: Number(to) })],
  remove: ['<recording>', project.remove],
};

const [name, ...args] = process.argv.slice(2);
try {
  if (name === 'record' && args.length === 2) {
    writeFileSync(args[1], `${JSON.stringify(inventRecording(args[0]), null, 2)}\n`);
  } else {
    const [usage, run] = Object.hasOwn(commands, name ?? '') ? commands[name] : [];
    if (!run) throw new Error(`usage: record <artifact folder> <recording.json> | ${Object.keys(commands).join(' | ')}`);
    const wanted = usage.match(/<[^>]+>/g)?.length ?? 0;
    if (args.length !== 3 + wanted) throw new Error(`usage: ${name} <project.json> <project> <person> ${usage}`);
    const [file, id, person, ...rest] = args;
    const result = run(file, { project: id, person }, ...rest);
    if (result) console.log(JSON.stringify(result, null, 2));
  }
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
