import { useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { FeedArticle as Article, PostMessage, TimelinePost } from "../api/unbuilt";
import type { Store } from "../data/store";
import { readStorage, writeStorage } from "../data/storage";
import { useService } from "../data/use-service";
import { interleave, uniqueArticles } from "../model/feed";
import { linkClick, navigate } from "../router";
import { AgentMark, agentName, useApp } from "../ui/parts";
import { FEED_WORD as F, SEP, W } from "../words";
import "./feed.css";

export type FeedView = "timeline" | "articles";
export function rememberedFeedView(): FeedView {
  return readStorage("feed.view") === "articles" ? "articles" : "timeline";
}

export const articleHref = (id: string) => `#/feed/a/${encodeURIComponent(id)}`;
interface Annotation { note?: string; underline?: [number, number] }

// A phone push unmounts the list. Keep reading state for this store only.
interface ReadingState {
  view: FeedView;
  focusSwitch?: boolean;
  scroll: Record<FeedView, number>;
  lastArticle?: number;
  annotations: Map<string, Map<string, Annotation>>;
  positions: Map<string, { ratio: number; paragraph?: string; offset: number }>;
}
const reading = new WeakMap<Store, ReadingState>();
function readingState(store: Store): ReadingState {
  let state = reading.get(store);
  if (!state) {
    state = { view: rememberedFeedView(), scroll: { timeline: 0, articles: 0 }, annotations: new Map(), positions: new Map() };
    reading.set(store, state);
  }
  return state;
}

function Message({ message }: { message: PostMessage }) {
  const { model } = useApp();
  return <div class="feed-message">
    <strong>{agentName(model, message.agent)}</strong>
    <time>{message.time}</time>
    <p>{message.text}</p>
  </div>;
}

function Post({ post }: { post: Article | TimelinePost }) {
  const article = "title" in post;
  return <article class="feed-post">
    <div class="feed-strand">
      <AgentMark id={post.agent} />
      <div>
        <Message message={article ? { ...post, text: post.reason } : post} />
        {post.quote && <blockquote><Message message={post.quote} /></blockquote>}
        {article && <a class="feed-source" href={articleHref(post.id)} onClick={linkClick}>
          {post.hero && <img src={post.hero.url} alt={post.hero.alt} />}
          <strong>{post.title}</strong>
          <span>{[post.source, post.day, post.time].join(SEP)}</span>
        </a>}
      </div>
    </div>
    {article && post.shares.map(share => <div class="feed-strand" key={share.agent}>
      <AgentMark id={share.agent} />
      {share.kind === "quote" ? <blockquote><Message message={share} /></blockquote> : <Message message={share} />}
    </div>)}
    {post.replies.map((reply, index) => <div class="feed-strand" key={index}>
      <AgentMark id={reply.agent} /><Message message={reply} />
    </div>)}
  </article>;
}

function Paragraph({ id, text: body, annotations }: { id: string; text: string; annotations: Map<string, Annotation> }) {
  const [annotation, setAnnotation] = useState<Annotation>(() => annotations.get(id) ?? {});
  const change = (next: Annotation) => {
    annotations.set(id, next);
    setAnnotation(next);
  };
  const copy = useRef<HTMLParagraphElement>(null);
  const { note, underline } = annotation;
  const mark = () => {
    if (underline) return change({ note });
    const selection = window.getSelection();
    if (!copy.current || !selection?.rangeCount || selection.isCollapsed) return;
    const range = selection.getRangeAt(0);
    if (!copy.current.contains(range.commonAncestorContainer)) return;
    const before = range.cloneRange();
    before.setStart(copy.current, 0);
    before.setEnd(range.startContainer, range.startOffset);
    const start = before.toString().length;
    change({ note, underline: [start, start + range.toString().length] });
  };
  return <section data-paragraph={id}>
    <p class="feed-copy" ref={copy}>{underline
      ? <>{body.slice(0, underline[0])}<u>{body.slice(...underline)}</u>{body.slice(underline[1])}</>
      : body}</p>
    <button type="button" onMouseDown={event => event.preventDefault()} onClick={mark}>{underline ? F.unmark : F.mark}</button>
    <details open={!!note}><summary>{F.note}</summary>
      <textarea aria-label={F.note} value={note ?? ""} onInput={event => change({ underline, note: event.currentTarget.value })} />
    </details>
  </section>;
}

function Reader({ article, state }: { article: Article; state: ReadingState }) {
  const reader = useRef<HTMLElement>(null);
  const [annotations] = useState(() => state.annotations.get(article.id) ?? new Map<string, Annotation>());
  useLayoutEffect(() => {
    state.annotations.set(article.id, annotations);
    const saved = state.positions.get(article.id), element = reader.current;
    if (!saved || !element) return;
    const target = Array.from(element.querySelectorAll<HTMLElement>("[data-paragraph]"))
      .find(node => node.dataset.paragraph === saved.paragraph);
    element.scrollTop = target ? target.offsetTop + saved.offset : saved.ratio * (element.scrollHeight - element.clientHeight);
  }, [state, article.id, annotations]);
  function remember(element: HTMLElement) {
    const top = element.scrollTop;
    let current: HTMLElement | undefined;
    for (const node of element.querySelectorAll<HTMLElement>("[data-paragraph]")) {
      if (node.offsetTop > top) break;
      current = node;
    }
    state.positions.set(article.id, {
      ratio: top / Math.max(1, element.scrollHeight - element.clientHeight),
      paragraph: current?.dataset.paragraph, offset: top - (current?.offsetTop ?? 0),
    });
  }
  return <article class="feed-reader" ref={reader} onScroll={event => remember(event.currentTarget)}>
    <div class="sub">{[article.source, article.author, article.day, article.time, F.minutes(article.minutes)].join(SEP)}</div>
    <h2>{article.title}</h2>
    <p><AgentMark id={article.agent} /> {article.reason}</p>
    {article.hero && <img src={article.hero.url} alt={article.hero.alt} />}
    {article.paragraphs.map(p => <Paragraph key={p.id} id={p.id} text={p.text} annotations={annotations} />)}
    {article.url && /^https?:\/\//i.test(article.url) && <a href={article.url} target="_blank" rel="noopener noreferrer">{F.original}</a>}
  </article>;
}

function useNewPosts(posts: readonly { postedAt: number }[]) {
  const latest = posts.reduce((max, item) => Math.max(max, item.postedAt), 0);
  const [seen, setSeen] = useState(latest);
  useLayoutEffect(() => { if (!seen && latest) setSeen(latest); }, [latest, seen]);
  return seen && latest > seen ? () => setSeen(latest) : undefined;
}

function Timeline({ articles }: { articles: readonly Article[] }) {
  const { store } = useApp();
  const timeline = useService(store.source.readTimeline, store.refreshes);
  const daily = timeline?.kind === "data" ? timeline.data.posts : [];
  const newShares = useNewPosts(articles), newDaily = useNewPosts(daily);
  const posts = useMemo(() => interleave(articles, daily), [articles, daily]);
  return <FeedList view="timeline" count={posts.length}
    showNew={newShares || newDaily ? () => { newShares?.(); newDaily?.(); } : undefined}>
    {posts.map(post => <Post key={`${"title" in post ? "article" : "daily"}:${post.id}`} post={post} />)}
  </FeedList>;
}

function FeedViewSwitch({ view, onReselect }: { view: FeedView; onReselect: () => void }) {
  const state = readingState(useApp().store);
  const active = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    state.view = view;
    writeStorage("feed.view", view);
    if (state.focusSwitch) active.current?.focus();
    state.focusSwitch = false;
  }, [state, view]);
  const switchView = (next: FeedView, keyboard: boolean) => {
    if (next === view) return onReselect();
    state.focusSwitch = keyboard;
    writeStorage("feed.view", next);
    navigate(next === "timeline" ? "#/feed" : "#/feed?view=articles", { replace: true });
  };
  return <header class="feed-tools">
      <div class="feed-switch" role="group" aria-label={F.view} onKeyDown={event => {
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        switchView(view === "timeline" ? "articles" : "timeline", true);
      }}>
        {(["timeline", "articles"] as const).map(key => <button type="button" key={key}
          ref={key === view ? active : undefined} tabIndex={key === view ? 0 : -1} aria-pressed={key === view}
          onClick={event => switchView(key, event.detail === 0)}>
          {key === view ? <strong>{F[key]}</strong> : F[key]}
        </button>)}
      </div>
    </header>;
}

function FeedList({ view, count, children, showNew }: {
  view: FeedView; count: number; children: preact.ComponentChildren; showNew?: () => void;
}) {
  const { store } = useApp(), state = readingState(store), list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (list.current) list.current.scrollTop = state.scroll[view];
  }, [state, view, count]);
  const top = () => {
    if (list.current) list.current.scrollTop = 0;
    state.scroll[view] = 0;
    showNew?.();
  };
  return <div class="feed-list" data-testid="screen-feed">
    <FeedViewSwitch view={view} onReselect={top} />
    {showNew && <button class="feed-new" type="button" onClick={top}>{F.newPosts}</button>}
    <div class="feed-scroll" aria-label={F[view]} ref={list} onScroll={event => { state.scroll[view] = event.currentTarget.scrollTop; }}>
      {count ? children : <p class="empty">{W.empty}</p>}
    </div>
  </div>;
}

function Articles({ articles }: { articles: readonly Article[] }) {
  const state = readingState(useApp().store);
  const [lastVisit] = useState(state.lastArticle);
  useLayoutEffect(() => {
    for (const item of articles) state.lastArticle = Math.max(state.lastArticle ?? 0, item.postedAt);
  }, [articles, state]);
  const boundary = articles.reduce((last, item, i) => lastVisit !== undefined && item.postedAt > lastVisit ? i : last, -1);
  return <FeedList view="articles" count={articles.length}>
    {articles.map((item, index) => <div key={item.id}>
      {item.day !== articles[index - 1]?.day && <h2 class="feed-day">{item.day}
        {index === 0 && <button type="button" disabled aria-label={F.filterLabel}>{F.filter}</button>}
      </h2>}
      <a class="feed-story" href={articleHref(item.id)} onClick={linkClick}>
        {item.hero && <img src={item.hero.url} alt={item.hero.alt} />}
        <h3>{item.title}</h3>
        <p>{item.summary}</p>
        <span class="sub">{[item.source, item.day].join(SEP)}<AgentMark id={item.agent} />
          {item.shares.map(share => <AgentMark key={share.agent} id={share.agent} />)}
        </span>
      </a>
      {index === boundary && <div class="feed-since">{F.since}</div>}
    </div>)}
  </FeedList>;
}

function Browse({ view, articles }: { view: FeedView; articles: readonly Article[] }) {
  return view === "timeline" ? <Timeline articles={articles} /> : <Articles articles={articles} />;
}

function useArticles() {
  const { store } = useApp(), feed = useService(store.source.readFeed, store.refreshes);
  return useMemo(() => feed?.kind === "data" ? uniqueArticles(feed.data) : [], [feed]);
}

export function FeedScreen({ view = rememberedFeedView() }: { view?: FeedView }) {
  return <Browse view={view} articles={useArticles()} />;
}

export function FeedArticle({ id }: { id: string }) {
  const { store, wide } = useApp(), state = readingState(store);
  const articles = useArticles(), article = articles.find(item => item.id === id);
  return <div class="feed-reading" data-testid="screen-feed-article">
    {article ? <>
      {wide && <Browse view={state.view} articles={articles} />}
      <Reader key={id} article={article} state={state} />
    </> : <p class="empty">{W.empty}</p>}
  </div>;
}
