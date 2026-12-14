import { type Browser, chromium } from "playwright-core";
import type { AnyTask, Start, Target, TaskRun } from "../model.ts";
import { ReferenceTools } from "../reference/tools.ts";

/** Replays each task's scripted reference solution through `ReferenceTools` on Playwright's Chromium. It
 * calls no model, so its tokens are null. It proves every task is solvable and every check is reachable. */
export class FixtureReference implements Target {
  readonly name = "fixture-reference";
  #browser: Browser | null = null;
  #tools: ReferenceTools | null = null;

  async open(): Promise<void> {
    this.#browser = await chromium.launch();
  }

  async run(task: AnyTask, start: Start, signal: AbortSignal): Promise<TaskRun> {
    if (!this.#browser) throw new Error("target is not open");
    const tools = new ReferenceTools(this.#browser, chromium, start);
    this.#tools = tools;
    signal.addEventListener("abort", () => void tools.dispose());
    const answer = await task.reference(tools, start);
    await tools.endRun();
    return { answer, steps: tools.steps, modelTokens: null, observations: tools.observations };
  }

  async release(): Promise<void> {
    await this.#tools?.dispose();
    this.#tools = null;
  }

  async close(): Promise<void> {
    await this.#browser?.close();
    this.#browser = null;
  }
}
