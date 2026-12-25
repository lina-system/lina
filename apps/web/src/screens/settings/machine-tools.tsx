import { useEffect, useState } from "preact/hooks";
import type { MachineTool } from "../../../../client/src/api/client";
import { machineToolLine } from "../../../../client/src/model/settings";
import { W } from "../../../../client/src/words";
import type { Source, WriteResult } from "../../../../client/src/data/source";
import { SETTINGS_WORD as S } from "../../../../client/src/settings-words";
import { ErrorLine, useApp } from "../../ui/parts";
import { SettingRow } from "../settings-parts";
import { writeError } from "../write-error";
import { useCoreNow, useSettings } from "./state";

const DEVICE_LOGIN = "auth.openai.com/codex/device";

function DevicePrompt({ machine, ask }: { machine: string; ask: string }) {
  const { store } = useApp(), [code, setCode] = useState<string>();
  useEffect(() => {
    const controller = new AbortController();
    let timer: number, hide: number;
    const read = async () => {
      const result = await store.source.codexPrompt(machine, ask, controller.signal);
      if (controller.signal.aborted) return;
      window.clearTimeout(hide);
      setCode(result.kind === "data" ? result.data.code ?? undefined : undefined);
      if (result.kind === "data" || (result.kind === "failed" && (result.offline || result.retryable))) {
        hide = window.setTimeout(() => setCode(undefined), 5000);
        timer = window.setTimeout(read, 2000);
      }
    };
    void read();
    return () => { controller.abort(); window.clearTimeout(timer); window.clearTimeout(hide); };
  }, [store, machine, ask]);
  return code ? (
    <li class="row settings-row"><div class="row-body">
      <span class="lines"><strong class="title">{code}</strong><a class="sub" href={`https://${DEVICE_LOGIN}`} target="_blank" rel="noopener noreferrer">{DEVICE_LOGIN}</a></span>
      <span class="settings-value">{W.deviceHint}</span>
    </div></li>
  ) : null;
}

/** Asks for one tool's sign-in on a machine, or takes the open request back. */
function useSignIn(machine: string, tool: MachineTool) {
  const { store, locked } = useSettings(), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const ask = tool.signingIn && tool.signInRequest, run = async <T,>(write: (source: Source) => Promise<WriteResult<T>>) => {
    setBusy(true);
    setError(undefined);
    const result = await store.write(write);
    if (!result.ok) setError(writeError("signIn", result));
    setBusy(false);
    return result;
  };
  return { ask, error, run, blocked: locked || busy, label: ask ? W.cancelLogin : tool.signingIn ? W.loginRequested : W.signIn,
    disabled: locked || busy || (!ask && (tool.signingIn || tool.missing)),
    submit: () => void (ask ? run((source) => source.cancelDeviceSignIn(machine, ask)) : run((source) => source.signInDevice(machine, tool.name))) };
}

export function ToolSignIn({ machine, tool }: { machine: string; tool: MachineTool }) {
  const { label, disabled, submit, error } = useSignIn(machine, tool);
  return <span class="settings-tool"><button type="button" class="settings-plain" disabled={disabled} onClick={submit}>{label === W.signIn ? S.signIn(tool.name) : label}</button><ErrorLine line={error} /></span>;
}

export function MachineToolRow({ machine, tool }: { machine: string; tool: MachineTool }) {
  const { wide } = useSettings(), now = useCoreNow(), look = wide ? "settings-plain" : "text-button", { ask, error, run, blocked, label, disabled, submit } = useSignIn(machine, tool);
  const [initiated, setInitiated] = useState<string>();
  const startDevice = async () => {
    const result = await run((source) => source.startCodexDevice(machine));
    if (result.ok) setInitiated(result.data.ask);
  };
  return <><SettingRow title={tool.name} sub={machineToolLine(tool, now)} error={error} testid="machine-tool" control={
    <button type="button" class={wide && !disabled && !ask && !(tool.signIn === "signed_in" && tool.signInChecked) ? "settings-save" : look} aria-label={`${tool.name} ${label}`} disabled={disabled} onClick={submit}>{label}</button>
  } />
    {tool.name === "codex" && !tool.signingIn && !tool.missing && <SettingRow title={W.noBrowser} control={
      <button type="button" class={look} aria-label={`${tool.name} ${W.deviceLogin}`} disabled={blocked} onClick={() => void startDevice()}>{W.deviceLogin}</button>
    } />}
    {ask && ask === initiated && !blocked && <DevicePrompt key={ask} machine={machine} ask={ask} />}
  </>;
}
