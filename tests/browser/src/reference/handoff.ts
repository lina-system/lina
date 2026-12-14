import { control } from "./control.ts";
import type { ToolContext } from "./tools.ts";

export interface HandoffResult {
  /** The person finished the step and gave control back. */
  returned: boolean;
  /** The URL of the active tab after the person returned it. */
  url: string;
}

/** Hands the active tab to the person (live view) and waits until they give it back. */
export async function handOff(ctx: ToolContext, reason: string): Promise<HandoffResult> {
  const page = ctx.page();
  const { returned } = await control<{ returned: boolean }>(ctx.start, "POST", "/handoff", { reason, url: page.url() });
  await ctx.settle(page);
  return { returned, url: page.url() };
}

/** Asks the person to approve a sensitive action. True when granted. */
export async function approve(ctx: ToolContext, action: string, detail: string): Promise<boolean> {
  const { granted } = await control<{ granted: boolean }>(ctx.start, "POST", "/approval", { action, detail });
  return granted;
}
