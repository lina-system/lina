import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { AgentCard, AgentChange, AgentSettings } from "../api/client";
import type { ReadResult } from "../data/source";
import { AgentMark, useApp } from "../ui/parts";
import { useOpen, useSideNav } from "../ui/side-nav";
import { W } from "../words";
import "./agent-settings.css";

export function AgentSettingsButton() {
  const open = useOpen();
  return <button type="button" class="text-button agent-settings-link" onClick={() => open({ kind: "agent-settings" })}>{W.agentSettings}</button>;
}

export function AgentSettingsScreen({ agent }: { agent: string }) {
  const { store } = useApp();
  const [read, setRead] = useState<ReadResult<AgentSettings> | null>(null);
  const [attempt, retry] = useState(0);
  useEffect(() => {
    let current = true;
    void store.source.agentSettings(agent).then((result) => { if (current) setRead(result); });
    return () => { current = false; };
  }, [agent, store, attempt]);
  const list = store.get("agents"), card = list?.agents.find((entry) => entry.id === agent);
  if (!read || !list) return <p class="empty">{W.loading}</p>;
  if (read.kind === "missing" || !card) return <p class="empty">{W.notFound}</p>;
  if (read.kind !== "data") return <p class="empty" role="alert">
    {read.kind === "failed" && read.denied ? W.agentDenied : W.agentLoadFailed}
    <button class="text-button" onClick={() => { setRead(null); retry(attempt + 1); }}>{W.retry}</button>
  </p>;
  return <Editor card={card} settings={read.data} />;
}

const fields = [
  ["display_name", W.agentName], ["color", W.faceColor], ["specialty", W.specialty],
  ["model", W.defaultRunner], ["reasoning_effort", W.effort], ["timezone", W.timezone],
] as const satisfies readonly [keyof AgentChange, string][];

function values(card: AgentCard, { timezone, reasoning_effort }: Pick<AgentSettings, "timezone" | "reasoning_effort">): Required<AgentChange> {
  return { display_name: card.name, color: card.color ?? "", specialty: card.specialty, model: card.model ?? "", reasoning_effort, timezone };
}

type Save = { kind: "idle" | "saving" } | { kind: "refused"; detail: string };

function Editor({ card, settings }: { card: AgentCard; settings: AgentSettings }) {
  const { store } = useApp(), side = useSideNav();
  const [saved, setSaved] = useState(() => values(card, settings));
  const [draft, setDraft] = useState(saved), [save, setSave] = useState<Save>({ kind: "idle" });
  const saveButton = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (save.kind === "refused") saveButton.current?.scrollIntoView?.({ block: "nearest" });
  }, [save]);
  const patch: AgentChange = {};
  for (const [key] of fields) if (draft[key] !== saved[key]) patch[key] = draft[key];
  const disabled = save.kind === "saving" || !Object.keys(patch).length;
  async function submit() {
    if (disabled) return;
    setSave({ kind: "saving" });
    const result = await store.write((source) => source.patchAgent(card.id, patch));
    if (!result.ok) return setSave({ kind: "refused", detail: result.detail ?? W.saveFailed });
    const written = values(result.data, draft);
    setSaved(written); setDraft(written); setSave({ kind: "idle" });
  }
  function talk() {
    side.close(card.id);
    document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus();
  }
  return <form class="agent-settings" onSubmit={(event) => { event.preventDefault(); void submit(); }} autoComplete="off">
    <div class="agent-settings-head"><AgentMark id={card.id} /><strong class="one-line">{card.name}</strong>
      <button type="button" class="text-button" onClick={talk}>{W.byTalking}</button>
    </div>
    <dl>
      {settings.taste_summary && <><dt>{W.tastes}</dt><dd>{settings.taste_summary}</dd></>}
      <dt>{W.relationship}</dt><dd>{settings.relationship}</dd>
    </dl>
    {fields.map(([key, label]) => <label key={key}>{label}
      <input name={key} value={draft[key]} spellcheck={false} disabled={save.kind === "saving"}
        placeholder={key === "color" ? "#325680" : undefined} list={key === "reasoning_effort" ? "agent-effort" : undefined}
        onInput={(event) => { setDraft({ ...draft, [key]: event.currentTarget.value }); setSave({ kind: "idle" }); }} />
    </label>)}
    <datalist id="agent-effort">{[...Object.keys(W.effortWord), "max"].map((value) => <option key={value} value={value}>{W.effortWord[value]}</option>)}</datalist>
    {save.kind === "refused" && <div role="alert">{save.detail}</div>}
    <button ref={saveButton} type="submit" disabled={disabled}>{W.save}</button>
  </form>;
}
