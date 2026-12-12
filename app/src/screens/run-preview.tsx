import type { Run, TaskItem } from "../api/client";
import { useActions } from "../ui/actions";
import { Box, ErrorLine, useApp } from "../ui/parts";
import { W } from "../words";

/**
 * A running run's web result (lina#601): while a node offers it, one button asks the core for the short-lived
 * address and opens it in a new tab. Nothing is drawn while the run is not running or no node offers it.
 */
export function PreviewAction({ run }: { readonly item: TaskItem; readonly run: Run }) {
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

/** The run action #600's list takes: `{ key, View }`. */
export const PREVIEW_ACTION = { key: "preview", View: PreviewAction } as const;
