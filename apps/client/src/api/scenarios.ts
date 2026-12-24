import type { OfficialScenario } from "./client";
import type { Scenario, ScenarioSummary } from "./unbuilt";

export const scenarioSummary = (item: OfficialScenario): ScenarioSummary =>
  ({ id: item.id, name: item.name.ko, mine: false, inputs: item.inputs.map(input => input.label.ko) });

/** An official definition names no agent: which one to recommend depends on the owner's own agents (lina#853). */
export const scenarioDetail = (item: OfficialScenario): Scenario => ({
  ...scenarioSummary(item),
  description: [item.summary.ko, item.availability.reason?.ko].filter(Boolean).join(" "),
  example: item.result.text.ko,
  steps: item.steps.map(step => step.text.ko),
  agent: null,
  reason: null,
});
