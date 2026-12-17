import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { AgentCard, AgentChange, AgentSettings } from "../api/client";
import type { ReadResult } from "../data/source";
import { PlusIcon } from "../ui/icons";
import { effortWord } from "../model/settings";
import { MODEL_USES } from "../model-uses-words";
import { navigate } from "../router";
import { AgentMark, useApp } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import { W } from "../words";
import "./agent-settings.css";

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

const FIELDS = { display_name: W.agentName, color: W.faceColor, specialty: W.specialty, model: W.defaultRunner, reasoning_effort: W.effort, timezone: W.timezone } as const satisfies Record<keyof AgentChange, string>;
const FIELD_KEYS = Object.keys(FIELDS) as (keyof AgentChange)[], FACES = 6;
const faceOf = (index: number) => getComputedStyle(document.documentElement).getPropertyValue(`--agent-${index % FACES}`).trim();

function FaceColour({ shown, onPick }: { shown: string; onPick: (color: string) => void }) {
  const faces = Array.from({ length: FACES }, (_, index) => faceOf(index)), own = !faces.includes(shown.toLowerCase());
  return (
    <fieldset class="agent-faces">
      <legend>{W.faceColor}</legend>
      {faces.map((face, index) => (
        <label key={index} style={{ "--face": face }}><input type="radio" name="color" value={face} aria-label={`${W.faceColor} ${index + 1}`} checked={face === shown.toLowerCase()} onChange={() => onPick(face)} /></label>
      ))}
      <label class={own ? "is-own" : undefined} style={own ? { "--face": shown } : undefined}>{own ? null : <PlusIcon />}<input type="color" aria-label={W.otherColor} value={shown} onInput={(event) => onPick(event.currentTarget.value)} /></label>
    </fieldset>
  );
}

function values(card: AgentCard, { timezone, reasoning_effort }: Pick<AgentSettings, "timezone" | "reasoning_effort">): Required<AgentChange> {
  return { display_name: card.name, color: card.color ?? "", specialty: card.specialty, model: card.model ?? "", reasoning_effort, timezone };
}

type Save = { kind: "idle" | "saving" } | { kind: "refused"; detail: string };

function Editor({ card, settings }: { card: AgentCard; settings: AgentSettings }) {
  const { model, store } = useApp(), side = useSideNav();
  const [saved, setSaved] = useState(() => values(card, settings));
  const [draft, setDraft] = useState(saved), [save, setSave] = useState<Save>({ kind: "idle" });
  const saveButton = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (save.kind === "refused") saveButton.current?.scrollIntoView?.({ block: "nearest" });
  }, [save]);
  const patch: AgentChange = {};
  for (const key of FIELD_KEYS) if (draft[key] !== saved[key]) patch[key] = draft[key];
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
    if (side.agent === card.id) side.close(card.id); else navigate({ name: "talk", id: card.id });
    window.setTimeout(() => document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus());
  }
  const edit = (change: Partial<typeof draft>) => { setDraft({ ...draft, ...change }); setSave({ kind: "idle" }); };
  const field = (key: keyof AgentChange) => (
    <label>{FIELDS[key]}<input name={key} value={draft[key]} spellcheck={false} onInput={(event) => edit({ [key]: event.currentTarget.value })} /></label>
  );
  const efforts = [...Object.keys(W.effortWord), "max"];
  return <form class="agent-settings" onSubmit={(event) => { event.preventDefault(); void submit(); }} autoComplete="off">
    <div class="agent-settings-head"><AgentMark id={card.id} /><strong class="one-line">{card.name}</strong>
      <button type="button" class="text-button" onClick={talk}>{W.byTalking}</button>
    </div>
    <dl>
      {settings.taste_summary && <><dt>{W.tastes}</dt><dd>{settings.taste_summary}</dd></>}
      <dt>{W.relationship}</dt><dd>{settings.relationship}</dd>
    </dl>
    <fieldset class="settings-form" disabled={save.kind === "saving"}>
      {field("display_name")}
      <FaceColour shown={draft.color || faceOf(model.agents.find((each) => each.id === card.id)?.index ?? 0)} onPick={(color) => edit({ color })} />
      {field("specialty")}
      {field("model")}
      <label>{FIELDS.reasoning_effort}<select name="reasoning_effort" value={draft.reasoning_effort} onChange={(event) => edit({ reasoning_effort: event.currentTarget.value })}>
        {!efforts.includes(draft.reasoning_effort) && <option value={draft.reasoning_effort}>{draft.reasoning_effort}</option>}
        {efforts.map((value) => <option key={value} value={value}>{value === "max" ? MODEL_USES.max : effortWord(value)}</option>)}
      </select></label>
      {field("timezone")}
    </fieldset>
    {save.kind === "refused" && <div role="alert">{save.detail}</div>}
    <button ref={saveButton} type="submit" class="settings-save" disabled={disabled}>{W.save}</button>
  </form>;
}
