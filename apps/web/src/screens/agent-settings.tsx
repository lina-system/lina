import { useEffect, useLayoutEffect, useRef, useState } from "preact/hooks";
import type { AgentCard, AgentChange, AgentSettings } from "../../../client/src/api/client";
import type { ReadResult } from "../../../client/src/data/source";
import { ChatIcon, PlusIcon } from "../ui/icons";
import { EFFORTS, effortWord, pickModel } from "../../../client/src/model/settings";
import { navigate } from "../router";
import { AgentMark, useApp } from "../ui/parts";
import { useSideNav } from "../ui/side-nav";
import { SETTINGS_WORD as S } from "../../../client/src/settings-words";
import { SEP, W } from "../../../client/src/words";
import "./agent-settings.css";

export function AgentSettingsScreen({ agent, page = false }: { agent: string; page?: boolean }) {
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
  return <Editor card={card} settings={read.data} page={page} />;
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

function Editor({ card, settings, page }: { card: AgentCard; settings: AgentSettings; page: boolean }) {
  const { model, store, wide } = useApp(), across = page && wide, side = useSideNav();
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
    // The write carries no revision, so an edited field that changed elsewhere is named once before mine replaces it.
    const read = await store.source.agentSettings(card.id);
    if (read.kind !== "data") return setSave({ kind: "refused", detail: W.agentLoadFailed });
    const latest = store.get("agents")?.agents.find((each) => each.id === card.id) ?? card;
    const now = values(latest, read.data), moved = FIELD_KEYS.filter((key) => patch[key] !== undefined && now[key] !== saved[key] && now[key] !== patch[key]);
    if (moved.length) {
      setSaved(now); setDraft({ ...now, ...patch });
      return setSave({ kind: "refused", detail: [S.conflict, ...moved.map((key) => `${FIELDS[key]} ${now[key]}`)].join(SEP) });
    }
    const result = await store.write((source) => source.patchAgent(card.id, patch));
    if (!result.ok) return setSave({ kind: "refused", detail: result.detail ?? W.saveFailed });
    const written = values(result.data, draft);
    setSaved(written); setDraft(written); setSave({ kind: "idle" });
  }
  function talk() {
    if (side.agent === card.id) return side.close(card.id, true);
    navigate({ name: "talk", id: card.id });
    window.setTimeout(() => document.querySelector<HTMLTextAreaElement>(".agent-talk-form textarea")?.focus());
  }
  const edit = (change: Partial<typeof draft>) => { setDraft({ ...draft, ...change }); setSave({ kind: "idle" }); };
  const field = (key: keyof AgentChange, choices?: readonly string[], placeholder?: string) => (
    <label>{FIELDS[key]}{choices ? <datalist id={`agent-${key}`}>{choices.map((choice) => <option key={choice} value={choice} />)}</datalist> : null}<input name={key} list={choices && `agent-${key}`} value={draft[key]} data-saved={saved[key]} placeholder={placeholder} spellcheck={false} onInput={(event) => edit({ [key]: event.currentTarget.value })} /></label>
  );
  const zone = field("timezone", Intl.supportedValuesOf("timeZone")), role = field("specialty", undefined, S.example.specialty), goals = model.agentGoals.find((each) => each.agent.id === card.id)?.goals.filter(({ item }) => item.state === "running").length ?? 0;
  const about = [card.specialty, goals > 0 && S.goals(goals)].filter(Boolean).join(SEP);
  return <form class={across ? "agent-settings is-page" : "agent-settings"} onSubmit={(event) => { event.preventDefault(); void submit(); }} autoComplete="off">
    <div class="agent-settings-head"><AgentMark id={card.id} /><span class="lines"><strong class="wrap-line">{card.name}</strong>{across && about ? <span class="sub wrap-line">{about}</span> : null}</span>
      <button type="button" class={across ? "text-button is-soft" : "text-button"} onClick={talk}>{across ? <ChatIcon /> : null}{W.byTalking}</button>
    </div>
    <dl>
      {settings.taste_summary && <><dt>{W.tastes}</dt><dd>{settings.taste_summary}</dd></>}
      <dt>{W.relationship}</dt><dd>{settings.relationship}</dd>
    </dl>
    <fieldset class="settings-form" disabled={save.kind === "saving"}>
      {field("display_name")}
      {across ? zone : role}
      <FaceColour shown={draft.color || faceOf(model.agents.find((each) => each.id === card.id)?.index ?? 0)} onPick={(color) => edit({ color })} />
      {across ? role : null}
      {field("model", (store.get("settingsModels")?.models ?? []).map(pickModel))}
      {across ? null : zone}
      <label>{FIELDS.reasoning_effort}<select name="reasoning_effort" value={draft.reasoning_effort} onChange={(event) => edit({ reasoning_effort: event.currentTarget.value })}>
        {!EFFORTS.some((value) => value === draft.reasoning_effort) && <option value={draft.reasoning_effort}>{draft.reasoning_effort}</option>}
        {EFFORTS.map((value) => <option key={value} value={value}>{effortWord(value)}</option>)}
      </select></label>
    </fieldset>
    {save.kind === "refused" && <div role="alert">{save.detail}</div>}
    <div class="agent-settings-actions"><button ref={saveButton} type="submit" class="settings-save" disabled={disabled}>{W.save}</button>
      {!disabled && <button type="button" class="text-button" onClick={() => { setDraft(saved); setSave({ kind: "idle" }); }}>{across ? W.cancel : W.undo}</button>}</div>
  </form>;
}
