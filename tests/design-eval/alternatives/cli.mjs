// node cli.mjs check <study.json>
// node cli.mjs keep <artifact folder> <new folder> [control=value ...]
// Exit codes: 0 done, 1 the study is not finished, 2 the command could not run.
import { keep } from './trial.mjs';
import { checkStudy } from './study.mjs';

const [name, ...args] = process.argv.slice(2);
try {
  if (name === 'check' && args.length === 1) {
    const report = await checkStudy(args[0]);
    console.log(JSON.stringify(report, null, 2));
    process.exitCode = report.missing.length ? 1 : 0;
  } else if (name === 'keep' && args.length >= 2) {
    const [dir, into, ...settings] = args;
    keep(dir, Object.fromEntries(settings.map((setting) => setting.split('=')).map(([control, value]) => [control, Number(value)])), into);
  } else {
    throw new Error('usage: check <study> | keep <artifact> <new folder> [control=value ...]');
  }
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
