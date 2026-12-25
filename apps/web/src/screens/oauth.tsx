import { useLayoutEffect, useState } from "preact/hooks";
import type { OAuth, Source } from "../../../client/src/data/source";
import { SETTINGS_WORD as S } from "../../../client/src/settings-words";
import { W } from "../../../client/src/words";
import "./oauth.css";

type Stage = { kind: "ready" | "cancelled" } | { kind: "pending"; flow: OAuth["OAuthStarted"] } | { kind: "cancelUnconfirmed"; flowId: string } | { kind: "connected"; id: string };
type Props = { source: Pick<Source, "oauthStatus" | "startOAuth" | "cancelOAuth" | "completeOAuth" | "revokeOAuth">; agents: readonly { id: string; name: string }[]; locked?: boolean };

export function OAuthForm({ source, agents, locked = false }: Props) {
  const [stage, setStage] = useState<Stage>({ kind: "ready" });
  const [error, setError] = useState(""), [busy, setBusy] = useState(false);
  const [agent, setAgent] = useState(""), [route, setRoute] = useState(""), [account, setAccount] = useState("");
  const [refused, setRefused] = useState("");
  const current = agent || agents[0]?.id || "";
  const pending = stage.kind === "pending" ? stage.flow : null;
  const ready = stage.kind === "ready" || stage.kind === "cancelled";
  useLayoutEffect(() => {
    if (!pending || busy) return;
    const controller = new AbortController();
    const check = async () => {
      const result = await source.oauthStatus(pending.flow_id, controller.signal);
      if (controller.signal.aborted) return;
      if (result.kind === "missing") { setStage({ kind: "ready" }); setError(W.loginExpired); return; }
      if (result.kind !== "data" || result.data.flow_id !== pending.flow_id || result.data.grant_id !== pending.grant_id) return;
      const { status, grant_id } = result.data;
      if (status === "pending") return;
      setError(status === "expired" ? W.loginExpired : status === "failed" ? W.loginFailed : "");
      if (status === "completed") setStage({ kind: "connected", id: grant_id });
      else setStage({ kind: status === "cancelled" ? "cancelled" : "ready" });
    };
    const visible = () => { if (document.visibilityState === "visible") void check(); };
    window.addEventListener("focus", check);
    document.addEventListener("visibilitychange", visible);
    return () => {
      controller.abort();
      window.removeEventListener("focus", check);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [busy, pending, source]);
  const run = async (action: () => Promise<void>) => {
    if (busy) return;
    setBusy(true); setError("");
    try { await action(); } catch { setError(W.writeFailed); } finally { setBusy(false); }
  };
  const cancel = async () => {
    const flowId = stage.kind === "cancelUnconfirmed" ? stage.flowId : pending?.flow_id;
    if (!flowId) return false;
    const result = await source.cancelOAuth(flowId).catch(() => null);
    if (!result?.ok || result.data?.flow_id !== flowId || result.data.status !== "cancelled") {
      setStage({ kind: "cancelUnconfirmed", flowId });
      return false;
    }
    setStage({ kind: "cancelled" }); return true;
  };
  const start = async () => {
    if (pending && !await cancel()) return;
    // The core picks the first address: its callback page when it can offer one. Each next try needs a paste.
    // A provider that refused the callback page for this account is asked with a loopback address the next time.
    const input = { agent: current, route: route.trim(), account: account.trim() || "default" }, key = JSON.stringify(input);
    const redirect_mode = !pending ? refused === key ? "loopback_ip" : undefined : pending.redirect_mode === "server" ? "loopback_ip" : pending.redirect_mode === "loopback_ip" ? "loopback_localhost" : "deep_link";
    const result = await source.startOAuth({ ...input, redirect_mode });
    if (!result.ok) {
      if (!redirect_mode && result.code === "registration_refused") setRefused(key);
      return setError(result.detail || W.writeFailed);
    }
    const url = new URL(result.data.authorize_url);
    if (url.protocol !== "https:" || !result.data.state || url.searchParams.get("state") !== result.data.state) return setError(W.badCallback);
    setStage({ kind: "pending", flow: result.data });
  };
  const finish = async (text: string) => {
    if (!pending) return;
    let url: URL;
    try { url = new URL(text); } catch { return setError(W.badCallback); }
    if (url.href.split("?")[0] !== pending.redirect_uri || url.hash || url.searchParams.get("state") !== pending.state) return setError(W.badCallback);
    if (url.searchParams.get("error") === "access_denied") { await cancel(); return; }
    if (!url.searchParams.get("code") || url.searchParams.has("error")) return setError(W.badCallback);
    const result = await source.completeOAuth(pending.flow_id, url.search.slice(1));
    if (result.ok) setStage({ kind: "connected", id: result.data.grant_id });
    else { setStage({ kind: "ready" }); setError(result.detail || W.writeFailed); }
  };
  const revoke = async () => {
    if (stage.kind !== "connected") return;
    const result = await source.revokeOAuth(stage.id);
    if (result.ok) setStage({ kind: "ready" }); else setError(result.detail || W.writeFailed);
  };
  return <form class="settings-form oauth-form" onSubmit={event => {
    event.preventDefault();
    if (!pending) { if (ready) void run(start); return; }
    const field = event.currentTarget.elements.namedItem("callback");
    if (field instanceof HTMLInputElement) { const text = field.value.trim(); field.value = ""; void run(() => finish(text)); }
  }}>
    <fieldset disabled={locked || busy || !ready}>
      <label>{W.agents}<select value={current} onChange={e => setAgent(e.currentTarget.value)}>{agents.map(a => <option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
      <label>{W.mcpRoute}<input required placeholder={S.example.server} value={route} onInput={e => setRoute(e.currentTarget.value)} /></label>
      <label>{W.mcpAccount}<input placeholder={W.mcpDefault} value={account} onInput={e => setAccount(e.currentTarget.value)} /></label>
    </fieldset>
    {stage.kind === "cancelled" && <span role="status">{W.loginCancelled}</span>}
    {stage.kind === "cancelUnconfirmed" && <>
      <span role="alert">{W.cancelUnconfirmed}</span>
      <button type="button" class="text-button" disabled={busy} onClick={() => void run(async () => { await cancel(); })}>{W.retryCancel}</button>
    </>}
    {ready && <button class="settings-save" disabled={locked || busy || !route.trim() || !current}>{W.signIn}</button>}
    {pending && <>
      <a class="text-button" href={pending.authorize_url} target="_blank" rel="noopener noreferrer">{W.openLogin}</a>
      <label>{W.callback}<input name="callback" type="password" autoComplete="off" placeholder={pending.redirect_uri} /></label>
      <button class="settings-save" disabled={busy}>{W.finishLogin}</button>
      {pending.redirect_mode !== "deep_link" && <button type="button" class="text-button" disabled={busy} onClick={() => void run(start)}>{W.nextLogin}</button>}
      <button type="button" class="text-button" disabled={busy} onClick={() => void run(async () => { await cancel(); })}>{W.cancel}</button>
    </>}
    {stage.kind === "connected" && <><span role="status">{W.loggedIn}</span><button type="button" class="text-button" disabled={busy} onClick={() => void run(revoke)}>{W.signOutMcp}</button></>}
    {error && <span role="alert">{error}</span>}
  </form>;
}
