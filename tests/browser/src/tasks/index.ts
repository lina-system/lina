import type { AnyTask } from "../model.ts";
import { bySuiteOrder } from "../scorer.ts";
import { tasks as act } from "./act.ts";
import { tasks as desktop } from "./desktop.ts";
import { tasks as files } from "./files.ts";
import { tasks as handoff } from "./handoff.ts";
import { tasks as http } from "./http.ts";
import { tasks as recovery } from "./recovery.ts";
import { tasks as signin } from "./signin.ts";
import { tasks as structure } from "./structure.ts";
import { tasks as tabs } from "./tabs.ts";
import { tasks as visual } from "./visual.ts";

/** Every task of the suite, in suite order. */
export const SUITE: AnyTask[] = [...structure, ...act, ...tabs, ...visual, ...signin, ...handoff, ...files, ...http, ...desktop, ...recovery].sort(bySuiteOrder);
