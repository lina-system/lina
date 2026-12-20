import { useLayoutEffect, useState } from "preact/hooks";
import type { ActivityLine, Run, TaskItem } from "../../../client/src/api/client";
import { backoffMs } from "../../../client/src/data/live";
import type { Store } from "../../../client/src/data/store";
import { latestRun } from "../../../client/src/model/items";
import { runStatus } from "../../../client/src/model/run-line";
import { W } from "../../../client/src/words";
import { ActivityDetails } from "./Details";
import { appendActivity } from "../../../client/src/activity/lines";
import "./details.css";

export function WorkerActivity({ store, task }: { store: Store; task: TaskItem }) {
  const run = latestRun(task);
  return run && !store.denied ? <Session key={run.run} store={store} taskId={task.id} run={run} /> : null;
}

type Activity = { lines: ActivityLine[]; state: "loading" | "ready" | "missing" | "failed" | "denied" };

function useActivity(store: Store, taskId: string, run: string) {
  const [activity, show] = useState<Activity>({ lines: [], state: "loading" });
  useLayoutEffect(() => {
    const controller = new AbortController();
    let lines: ActivityLine[] = [], reading = false, again = false, attempt = 0;
    let retry: number | undefined;
    async function read() {
      if (reading) { again = true; return; }
      window.clearTimeout(retry);
      reading = true;
      const result = await store.source.runActivity(run, lines.at(-1)?.seq ?? 0, controller.signal);
      if (controller.signal.aborted) return;
      reading = false;
      if (result.kind === "failed" && result.denied) {
        show({ lines: [], state: "denied" });
        store.credentialRefused();
        return;
      }
      if (result.kind === "missing") {
        lines = [];
        show({ lines, state: "missing" });
      } else if (result.kind === "failed") {
        show({ lines, state: "failed" });
        retry = window.setTimeout(read, backoffMs(attempt++, Math.random));
      } else {
        attempt = 0;
        if (result.kind === "data" && result.data.length) lines = appendActivity(lines, result.data);
        show({ lines, state: "ready" });
      }
      if (again) { again = false; void read(); }
    }
    const unsubscribe = store.watchRun(run, () => {
      void store.invalidate([["item", taskId]]);
      void read();
    });
    void read();
    return () => { unsubscribe(); controller.abort(); window.clearTimeout(retry); };
  }, [store, taskId, run]);
  return activity;
}

function Session({ store, taskId, run }: { store: Store; taskId: string; run: Run }) {
  const { lines, state } = useActivity(store, taskId, run.run);
  const [stop, setStop] = useState<"ready" | "pending" | "failed">("ready");
  async function cancel() {
    if (stop === "pending") return;
    setStop("pending");
    const result = await store.write((source) => source.cancelRun(run.run));
    if (!result.ok) {
      if (result.status === 401 || result.status === 403) store.credentialRefused();
      if (result.status === 409) void store.invalidate([["item", taskId]]);
      setStop("failed");
    }
  }
  if (state === "denied" || store.denied) return <p role="alert">{W.appTokenRefused}</p>;
  return (
    <section class="worker-activity" aria-label={W.runs}>
      <div class="act-status">
        <span role="status">{runStatus(run)}</span>
        {state === "ready" && run.state === "running" && <button type="button" class="text-button" disabled={stop === "pending"} onClick={cancel}>{W.talkStop}</button>}
      </div>
      {state === "failed" && <p role="alert">{W.readFailed()}</p>}
      {state === "missing" && <p role="alert">{W.notFound}</p>}
      {stop === "failed" && run.state === "running" && <p role="alert">{W.writeFailed}</p>}
      {lines.length > 0 && <ActivityDetails lines={lines} run={run} />}
    </section>
  );
}
