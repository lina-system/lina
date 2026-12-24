import type { ComponentChildren } from "preact";
import { useCallback, useState } from "preact/hooks";
import { useService } from "../data/use-service";
import { linkClick } from "../router";
import { SettingRow } from "./settings-parts";
import { SearchIcon } from "../ui/icons";
import { NoMatch } from "../ui/no-match";
import { AgentMark, agentName, Disclosure, useApp } from "../ui/parts";
import { SCENARIO_WORD as S, SEP, W } from "../../../client/src/words";
import "./scenarios.css";

export function ScenarioRow({ lead }: { lead?: ComponentChildren }) {
  return <SettingRow to="#/scenarios" title={S.title} lead={lead} testid="nav-scenarios" />;
}

export function ScenarioEntry({ agent }: { agent: string }) {
  return <a class="scenario-entry" href={`#/scenarios?agent=${encodeURIComponent(agent)}`} onClick={linkClick}>{S.title}</a>;
}

const EmptyCard = ({ title }: { title: string }) => <p class="empty scenario-empty is-framed">
  <span class="scenario-mark" aria-hidden="true">
    <svg class="icon icon-stroke" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="var(--icon-stroke)" stroke-linecap="round" stroke-linejoin="round" focusable="false">
      <path d="M13 5h8M13 12h8M13 19h8M3 17l2 2 4-4M3 7l2 2 4-4" />
    </svg>
  </span>{title}
</p>;

/** A read that failed is not an empty catalog, so it never gets the empty card. */
const ReadFailed = () => <p class="scenario-loading" role="alert">{W.readFailed(S.title)}</p>;

export function ScenarioCatalog() {
  const { store } = useApp();
  const result = useService(store.source.readScenarios);
  const [query, setQuery] = useState("");
  const all = result?.kind === "data" ? result.data : [], words = query.trim().toLowerCase();
  const entries = all.filter(item => [item.name, ...item.inputs].join(" ").toLowerCase().includes(words));
  return <div class="scenario-catalog" data-testid="screen-scenarios" data-search>
    {!result && <p class="scenario-loading" role="status">{W.loading}</p>}
    {result?.kind === "failed" ? <ReadFailed /> : result && result.kind !== "data" && <EmptyCard title={W.empty} />}
    {all.length > 0 && <input type="search" aria-label={S.search} placeholder={S.search}
      value={query} onInput={event => setQuery(event.currentTarget.value)} />}
    {result?.kind === "data" && !words && !all.some(item => item.mine) && <EmptyCard title={S.none} />}
    {words && !entries.length && <div class="empty scenario-empty">
      <span class="scenario-mark" aria-hidden="true"><SearchIcon /></span><NoMatch onClear={() => setQuery("")} />
    </div>}
    {[true, false].map(mine => {
      const group = entries.filter(item => item.mine === mine);
      return group.length ? <section key={String(mine)}>
        <h2>{mine ? S.mine : S.official}<span class="scenario-count">{group.length}</span></h2>
        <ul class="group-card scenario-list">{group.map(item => <li key={item.id}>
          <a href={`#/scenarios/${encodeURIComponent(item.id)}`} onClick={linkClick}>
            <span class="lines"><span class="scenario-name one-line">{item.name}</span>
              <span class="sub one-line">{item.inputs.join(SEP)}</span></span><Disclosure />
          </a>
        </li>)}</ul>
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
    </> : result?.kind === "failed" ? <ReadFailed /> : result ? <EmptyCard title={W.empty} /> : <p class="scenario-loading" role="status">{W.loading}</p>}
    <button type="button" class="scenario-start" disabled>{S.start}</button>
  </article>;
}
