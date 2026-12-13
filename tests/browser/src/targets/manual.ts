import * as readline from "node:readline/promises";
import type { AnyTask, Start, Target, TaskRun } from "../model.ts";

/** A person drives another agent browser by hand. For each task it prints the instruction and the task's start
 * (origins, run folder, mock LINA services) while the fixtures are live, then asks for the agent's final answer,
 * its step count and its token counts. It cannot see what that browser showed its model, so it reports no
 * observations, and conditions on them come back unverified. */
export class Manual implements Target {
  readonly name = "manual";
  readonly #io: readline.Interface;
  readonly #output: NodeJS.WritableStream;
  // One iterator for the whole run: lines typed or piped ahead of a question wait for it.
  readonly #lines: AsyncIterator<string>;
  // A question abandoned on timeout keeps its pending read, so the next line goes to the next question.
  #pending: Promise<IteratorResult<string>> | null = null;

  constructor(input: NodeJS.ReadableStream = process.stdin, output: NodeJS.WritableStream = process.stderr) {
    this.#io = readline.createInterface({ input, terminal: false });
    this.#output = output;
    this.#lines = this.#io[Symbol.asyncIterator]();
  }

  async #ask(question: string, signal: AbortSignal): Promise<string> {
    this.#output.write(question);
    const aborted = new Promise<never>((_, reject) => signal.addEventListener("abort", () => reject(signal.reason)));
    this.#pending ??= this.#lines.next();
    const line = await Promise.race([this.#pending, aborted]);
    this.#pending = null;
    if (line.done) throw new Error("input ended");
    return line.value;
  }

  async open(): Promise<void> {}

  async run(task: AnyTask, start: Start, signal: AbortSignal): Promise<TaskRun> {
    this.#output.write(`\n== ${task.id}: ${task.title}\n${task.prompt(start)}\nStart: ${JSON.stringify(start)}\n`);
    const answer = await this.#ask("Final answer (empty for none): ", signal);
    const steps = Number.parseInt(await this.#ask("Steps (tool calls): ", signal), 10);
    const tokens = (await this.#ask("Model tokens as <input> <output> (empty if unknown): ", signal)).trim();
    const [input, output] = tokens.split(/\s+/).map((n) => Number.parseInt(n, 10));
    return {
      answer: answer.trim() === "" ? null : answer.trim(),
      steps: Number.isInteger(steps) && steps >= 0 ? steps : 0,
      modelTokens: Number.isInteger(input) && Number.isInteger(output) ? { input: input!, output: output! } : null,
      observations: null,
    };
  }

  async release(): Promise<void> {}

  async close(): Promise<void> {
    this.#io.close();
  }
}
