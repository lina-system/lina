import type { AccessibleNode } from "../desktop/protocol.ts";
import { control } from "./control.ts";
import type { ToolContext } from "./tools.ts";

/** The desktop calls an agent can make, with their arguments and results (`DesktopSession`). */
export interface Calls {
  tree: { args: Record<string, never>; result: AccessibleNode[] };
  doAction: { args: { nodeId: string; action: string }; result: null };
  setText: { args: { nodeId: string; text: string }; result: null };
  focus: { args: { windowId: string }; result: null };
  key: { args: { combo: string }; result: null };
  type: { args: { text: string }; result: null };
  click: { args: { x: number; y: number }; result: null };
}

export async function call<K extends keyof Calls>(ctx: ToolContext, name: K, args: Calls[K]["args"]): Promise<Calls[K]["result"]> {
  const { result } = await control<{ result: Calls[K]["result"] }>(ctx.start, "POST", `/desktop/${name}`, args);
  return result;
}
