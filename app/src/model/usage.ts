import type { CoreModelsState } from "../api/client";

/** OCX's own line: how many models magpie lists. The core serves no link state, so no machine is named down. */
export interface OcxView {
  readonly enabled: number;
  readonly down: readonly string[];
}

export function ocxView(state: CoreModelsState | undefined): OcxView | null {
  if (!state || state.enabled === null) return null;
  return { enabled: state.enabled, down: [] };
}
