import { expect, test } from "vitest";
import type { GoalItem } from "../api/client";
import { runningAgents, type AgentGoals } from "./items";

// lina-app#514: the chat list marks an agent while one of its goals runs. Only the core's `running` state counts.

const goal = (id: string, state: GoalItem["state"]): GoalItem => ({
  id,
  kind: "goal",
  title: id,
  state,
  detail: [],
  since: 0,
  line: "",
  agent: "ag",
  doer: null,
  on_person: false,
  goal_id: null,
  task_id: null,
  conversation_id: `conv-${id}`,
  due: null,
  goal: { area: null, purpose: null, direction: "", decided: [], decisions: [], tasks_verified: 0, tasks_planned: 1, waits: [] },
});

const keeps = (agent: string, ...states: GoalItem["state"][]): AgentGoals[number] => ({
  agent: { id: agent, name: agent },
  goals: states.map((state, index) => ({ id: `${agent}-${index}`, title: `${agent}-${index}`, agent, item: goal(`${agent}-${index}`, state) })),
});

test("an agent with a running goal is marked, however many other goals it keeps", () => {
  expect([...runningAgents([keeps("a", "waiting", "running"), keeps("b", "waiting"), keeps("c", "running")])].sort()).toEqual(["a", "c"]);
});

test("a goal that waits, is held, stopped or stuck is not running", () => {
  expect(runningAgents([keeps("a", "waiting", "not_started", "stopped", "stuck")]).size).toBe(0);
  expect(runningAgents([]).size).toBe(0);
});
