export const UNBUILT = {
  feed: "lina#807",
  timeline: "lina#338",
  scenarios: "lina#852",
  scenarioAuthoring: "lina#897",
} as const;

export interface FeedArticle {
  id: string;
  title: string;
  source: string;
  author: string;
  day: string;
  time: string;
  postedAt: number;
  minutes: number;
  agent: string;
  reason: string;
  summary: string;
  paragraphs: readonly { id: string; text: string }[];
  url?: string;
  /** Contributions belong to the same article id, never separate recommendations. */
  shares: readonly (PostMessage & { kind: "reply" | "quote" })[];
  hero?: { url: string; alt: string; document?: boolean };
  quote?: PostMessage & { id: string };
  replies: readonly PostMessage[];
}

export interface PostMessage {
  agent: string;
  time: string;
  text: string;
}

export interface TimelinePost extends PostMessage {
  id: string;
  postedAt: number;
  quote?: PostMessage & { id: string };
  replies: readonly PostMessage[];
}

export interface Timeline {
  posts: readonly TimelinePost[];
  /** Enforced by the World server. */
  dailyCap?: number;
}

export interface ScenarioSummary {
  id: string;
  name: string;
  mine: boolean;
  inputs: readonly string[];
  illustration?: string;
}

export interface Scenario extends ScenarioSummary {
  description: string;
  example: string;
  steps: readonly string[];
  agent: string | null;
  reason: string | null;
}

export type ServiceResult<T> =
  | { kind: "unbuilt"; issue: typeof UNBUILT[keyof typeof UNBUILT] }
  | { kind: "data"; data: T }
  | { kind: "missing" | "retired" | "failed" };

export const readFeed = async (): Promise<ServiceResult<readonly FeedArticle[]>> =>
  ({ kind: "unbuilt", issue: UNBUILT.feed });
export const readTimeline = async (): Promise<ServiceResult<Timeline>> =>
  ({ kind: "unbuilt", issue: UNBUILT.timeline });
export const readScenarios = async (): Promise<ServiceResult<readonly ScenarioSummary[]>> =>
  ({ kind: "unbuilt", issue: UNBUILT.scenarios });
export const readScenario = async (_id: string): Promise<ServiceResult<Scenario>> =>
  ({ kind: "unbuilt", issue: UNBUILT.scenarios });
