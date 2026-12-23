// node cli.mjs record <request.json> <artifact folder> <record.json>
// node cli.mjs supersede <record.json> <later request.json>
// node cli.mjs resume <record.json> <artifact folder>
// Exit codes: 0 done or applied, 1 not applied, 2 the command could not run.
import { existsSync, readFileSync } from 'node:fs';
import { createRecord, resume, supersede, updateRecord, writeRecord } from './record.mjs';

const json = (file) => JSON.parse(readFileSync(file, 'utf8'));
const commands = {
  record: [3, (request, dir, file) => {
    // It may hold later corrections and attempts.
    if (existsSync(file)) throw new Error(`${file} already holds a record`);
    writeRecord(file, createRecord(json(request), dir));
  }],
  supersede: [2, (file, request) => updateRecord(file, (record) => supersede(record, json(request)))],
  resume: [2, (file, dir) => {
    const report = resume(file, dir);
    console.log(JSON.stringify(report, null, 2));
    process.exitCode = report.applied ? 0 : 1;
  }],
};

const [name, ...args] = process.argv.slice(2);
const [arity, run] = Object.hasOwn(commands, name ?? '') ? commands[name] : [];
try {
  if (args.length !== arity) throw new Error('usage: record <request> <artifact> <record> | supersede <record> <request> | resume <record> <artifact>');
  run(...args);
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
