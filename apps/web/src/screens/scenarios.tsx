import { useCallback, useState } from "preact/hooks";
import { useService } from "../data/use-service";
import { linkClick } from "../router";
import { SettingRow } from "./settings-parts";
import { AgentMark, agentName, useApp } from "../ui/parts";
import { SCENARIO_WORD as S, SEP, W } from "../../../client/src/words";
import "./scenarios.css";

export function ScenarioRow() {
  return <SettingRow to="#/scenarios" title={S.title} testid="nav-scenarios" />;
}

export function ScenarioEntry({ agent }: { agent: string }) {
  return <a class="scenario-entry" href={`#/scenarios?agent=${encodeURIComponent(agent)}`} onClick={linkClick}>{S.title}</a>;
}

export function ScenarioCatalog() {
  const { store } = useApp();
  const result = useService(store.source.readScenarios);
  const [query, setQuery] = useState("");
  const entries = result?.kind === "data" ? result.data.filter(item =>
    [item.name, ...item.inputs].join(" ").includes(query.trim())) : [];
  return <div class="scenario-catalog" data-testid="screen-scenarios">
    {result?.kind === "data" && <input type="search" aria-label={S.search} placeholder={S.search}
      value={query} onInput={event => setQuery(event.currentTarget.value)} />}
    {!entries.length && <p class="empty empty-row">{query ? W.searchNone : W.empty}</p>}
    {[false, true].map(mine => {
      const group = entries.filter(item => item.mine === mine);
      return group.length ? <section key={String(mine)}>
        <h2>{mine ? S.mine : S.official}</h2>
        <div class="scenario-grid">{group.map(item => <a key={item.id} class="scenario-tile"
          href={`#/scenarios/${encodeURIComponent(item.id)}`} onClick={linkClick}>
          {item.illustration && <img src={item.illustration} alt="" />}
          <strong>{item.name}</strong><span class="sub">{item.inputs.join(SEP)}</span>
        </a>)}</div>
      </section> : null;
    })}
  </div>;
}

export function ScenarioDetail({ id }: { id: string }) {
  const { store, model } = useApp();
  const result = useService(useCallback(() => store.source.readScenario(id), [store, id]));
  const item = result?.kind === "data" ? result.data : null;
  return <article class="scenario-detail" data-testid="screen-scenario">
    {item ? <>
      <span class="sub">{item.mine ? S.mine : S.official}</span>
      <h2>{item.name}</h2>
      <p>{item.description}</p>
      <h3>{S.example}</h3><p class="scenario-example group-card">{item.example}</p>
      <h3>{S.inputs}</h3><p>{item.inputs.join(SEP)}</p>
      <h3>{S.steps}</h3><ol>{item.steps.map((step, index) => <li key={index}>{step}</li>)}</ol>
      <h3>{S.agent}</h3>
      <div class="scenario-agent group-card"><AgentMark id={item.agent} />
        <div><strong>{agentName(model, item.agent)}</strong><p class="sub">{item.reason}</p></div>
      </div>
    </> : <p class="empty">{W.empty}</p>}
    <button type="button" class="scenario-start" disabled>{S.start}</button>
  </article>;
}
