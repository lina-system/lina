import { useActions } from "../ui/actions";
import { Box, ErrorLine, useApp } from "../ui/parts";
import { W } from "../../../client/src/words";
import type { RunAction, RunActionProps } from "./run-actions";

/**
 * A running run's web result (lina#601): while a node offers it, one button asks the core for the short-lived
 * address and opens it in a new tab. Nothing is drawn while the run is not running or no node offers it.
 */
export function PreviewAction({ run }: RunActionProps) {
  const { store } = useApp(), actions = useActions(), key = `preview:${run.run}`;
  const offered = run.state === "running" && Boolean(store.get("previews")?.previews.some((p) => p.run === run.run));
  if (!offered) return null;
  const open = async () => {
    // Opened before the request so the browser keeps it as the person's click; it never reaches back to the app.
    const tab = window.open("about:blank", "_blank");
    if (tab) tab.opener = null;
    const address = await actions.openPreview(run.run);
    if (!address) tab?.close();
    else if (tab) tab.location.replace(address);
    else window.open(address, "_blank", "noopener");
  };
  return (
    <Box title={W.preview} testid="run-preview">
      <button type="button" class="text-button" disabled={actions.busy(key)} onClick={() => void open()} data-testid="preview-open">{W.previewOpen}</button>
      <ErrorLine line={actions.error(key)?.line} />
    </Box>
  );
}

export const PREVIEW_ACTION: RunAction = { key: "preview", View: PreviewAction };
