import type { FeedArticle } from "../api/unbuilt";

/** `draft` is memo text the person has typed but neither saved nor cancelled. */
export interface Annotation { note?: string; notedAt?: string; draft?: string; underline?: [number, number] }
/** Provisional: the length of a post drawn in the design. */
export const POST_LIMIT = 500;
export interface PersonalPost { text: string; time: string; photo?: File }
export interface FeedReading {
  lastArticle?: number;
  lastTimeline?: number;
  annotations: Map<string, Map<string, Annotation>>;
}

export function uniqueArticles(articles: readonly FeedArticle[]) {
  const byId = new Map<string, FeedArticle>();
  for (const item of articles) {
    const first = byId.get(item.id);
    if (!first) byId.set(item.id, item);
    else if (first.agent !== item.agent && !first.shares.some(share => share.agent === item.agent)) {
      byId.set(item.id, { ...first, shares: [...first.shares,
        { agent: item.agent, text: item.reason, time: item.time, kind: "reply" }] });
    }
  }
  return [...byId.values()];
}

type Dated = { postedAt: number };
const newest = (a: Dated, b: Dated) => b.postedAt - a.postedAt;

/** Preserve each source's chronology. When articles run out, keep the remaining public posts. */
export function interleave<A extends Dated, D extends Dated>(articles: readonly A[], daily: readonly D[]) {
  const reads = [...articles].sort(newest), posts = [...daily].sort(newest);
  const result: (A | D)[] = [];
  let a = 0, d = 0, previousDaily = false;
  while (a < reads.length || d < posts.length) {
    const takeDaily: boolean = a === reads.length || (!previousDaily && d < posts.length && posts[d].postedAt > reads[a].postedAt);
    result.push(takeDaily ? posts[d++] : reads[a++]);
    previousDaily = takeDaily;
  }
  return result;
}
