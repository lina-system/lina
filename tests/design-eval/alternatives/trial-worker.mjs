// One trial in its own thread, because the shared runner waits for its child process.
import { parentPort, workerData } from 'node:worker_threads';
import { tryOut } from './trial.mjs';

const { record, interaction, dir, values } = workerData;
parentPort.postMessage(tryOut(record, interaction, dir, values));
