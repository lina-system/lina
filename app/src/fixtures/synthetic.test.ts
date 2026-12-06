// @vitest-environment node
import { expect, test } from "vitest";
import { scanText } from "../../scripts/check-personal-data.ts";
import { generateScene, SCENE_COUNTS, SYNTHETIC_SEED } from "./synthetic";

const NOW = 1_793_700_000;
const scene = generateScene(SYNTHETIC_SEED, { now: NOW });

test("generates the same scene from the same seed and moves names with the seed", () => {
  expect(generateScene(SYNTHETIC_SEED, { now: NOW })).toEqual(scene);
  const names = new Set([1, 2, 3, 4, 5].map((offset) => generateScene(SYNTHETIC_SEED + offset, { now: NOW }).agents.agents.map((agent) => agent.name).join()));
  expect(names.size).toBeGreaterThan(1);
});

test("the scene holds what every screen needs: one list of goals, tasks and waits", () => {
  const goals = scene.rows.filter((row) => row.kind === "goal");
  const tasks = scene.rows.filter((row) => row.kind === "task");
  const todos = scene.rows.filter((row) => row.kind === "todo");
  expect(scene.agents.agents).toHaveLength(SCENE_COUNTS.agents);
  expect(goals).toHaveLength(SCENE_COUNTS.goals);
  expect(tasks).toHaveLength(SCENE_COUNTS.tasks);
  expect(todos).toHaveLength(SCENE_COUNTS.todos);
  // Every row has a unique id, an owner among the agents, and a goal that is a row of the list.
  expect(new Set(scene.rows.map((row) => row.id)).size).toBe(scene.rows.length);
  const agents = new Set(scene.agents.agents.map((agent) => agent.id));
  const ids = new Set(scene.rows.map((row) => row.id));
  for (const row of scene.rows) {
    expect(agents.has(row.agent), row.id).toBe(true);
    if (row.goal_id !== null) expect(ids.has(row.goal_id), row.id).toBe(true);
  }
  expect(todos.filter((row) => row.on_person && row.goal_id !== null)).toHaveLength(SCENE_COUNTS.questions);
  expect(todos.filter((row) => row.on_person && row.goal_id === null)).toHaveLength(SCENE_COUNTS.mine);
});

test("names are invented and titles are Korean", () => {
  for (const agent of scene.agents.agents) expect(agent.name).toMatch(/^[A-Z][a-z]{3,6}$/);
  for (const row of scene.rows) expect(row.title).toMatch(/^[가-힣 :]+$/);
});

test("the scene contains no personal-data pattern or configured name", () => {
  expect(scanText(JSON.stringify(scene), "scene.json", process.env.PERSONAL_DATA_NAMES)).toEqual([]);
});
