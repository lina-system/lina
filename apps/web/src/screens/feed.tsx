import { createPortal } from "preact/compat";
import { useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { FeedArticle as Article, PostMessage, ServiceResult, TimelinePost } from "../../../client/src/api/unbuilt";
import type { Store } from "../../../client/src/data/store";
import { readStorage, writeStorage } from "../../../client/src/data/storage";
import { useService } from "../data/use-service";
import { type Annotation, type FeedReading, type PersonalPost, POST_LIMIT, interleave, uniqueArticles } from "../../../client/src/model/feed";
import { back, currentPath, linkClick, navigate, openPage, parse } from "../router";
import { ChevronIcon, CloseIcon, NoteIcon } from "../ui/icons";
import { ListFilters } from "../ui/list-filters";
import { AgentMark, agentName, PersonMark, personName, useApp, useDismiss } from "../ui/parts";
import { PhonePage } from "../ui/phone-page";
import { FEED_WORD as F, SEP, W } from "../../../client/src/words";
import { useAddress } from "./desk-media";
import "./feed.css";

export type FeedView = "timeline" | "articles";
export function rememberedFeedView(): FeedView {
  return readStorage("feed.view") === "articles" ? "articles" : "timeline";
}

export const articleHref = (id: string) => `#/feed/a/${encodeURIComponent(id)}`;

// A phone push unmounts the list. Keep reading state for this store only.
interface ReadingState extends FeedReading {
  view: FeedView;
  focusSwitch?: boolean;
  scroll: Record<FeedView, number>;
  positions: Map<string, { ratio: number; paragraph?: string; offset: number }>;
  /** Days the person unfolded or folded. */
  days: Map<string, boolean>;
}
const reading = new WeakMap<Store, ReadingState>();
function readingState(store: Store): ReadingState {
  let state = reading.get(store);
  if (!state) {
    const initial = store.source.initialFeedReading?.() ?? { annotations: new Map() };
    state = { ...initial, view: rememberedFeedView(), scroll: { timeline: 0, articles: 0 }, positions: new Map(), days: new Map() };
    reading.set(store, state);
  }
  return state;
}

const clock = () => new Date().toTimeString().slice(0, 5);

const Glyph = ({ path }: { path: string }) => <svg class="icon icon-stroke" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="var(--icon-stroke)" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false"><path d={path} /></svg>;

/** What an empty screen says. A failed read has no result kind yet, so it stays at loading. */
function missing(...results: (ServiceResult<unknown> | undefined)[]) {
  if (results.some(result => !result)) return W.loading;
  return results.some(result => result?.kind === "unbuilt") ? F.unbuilt : W.empty;
}

function Photo({ file }: { file: File }) {
  const url = useAddress(file);
  return url && <img class="feed-photo" src={url} alt={F.photo} />;
}

function Message({ message }: { message: PostMessage | PersonalPost }) {
  const { model, store } = useApp();
  return <div class="feed-message">
    <strong>{"agent" in message ? agentName(model, message.agent) : personName(store)}</strong>
    <time>{message.time}</time>
    {message.text && <p>{message.text}</p>}
    {"photo" in message && message.photo && <Photo file={message.photo} />}
  </div>;
}

function Cover({ hero }: Pick<Article, "hero">) {
  return hero ? <img class={hero.document ? "feed-document" : undefined} src={hero.url} alt={hero.alt} /> : null;
}

function Post({ post, selected }: { post: Article | TimelinePost; selected?: string }) {
  const article = "title" in post;
  return <><article class="feed-post">
    <div class="feed-strand">
      <AgentMark id={post.agent} />
      <div>
        <Message message={article ? { ...post, text: post.reason } : post} />
        {post.quote && <blockquote><Message message={post.quote} /></blockquote>}
        {article && <a class="feed-source" href={articleHref(post.id)} onClick={linkClick} aria-current={post.id === selected ? "page" : undefined}>
          <Cover hero={post.hero} />
          <strong>{post.title}</strong>
          <span>{[post.source, post.day, post.time].join(SEP)}</span>
        </a>}
      </div>
    </div>
    {post.replies.map((reply, index) => <div class="feed-strand" key={index}>
      <AgentMark id={reply.agent} /><Message message={reply} />
    </div>)}
  </article>
    {article && post.shares.map(share => <article class="feed-post" key={share.agent}>
      <div class="feed-strand">
        <AgentMark id={share.agent} />
        {share.kind === "quote" ? <blockquote><Message message={share} /></blockquote> : <Message message={share} />}
      </div>
    </article>)}
  </>;
}

function Paragraph({ id, text: body, annotations, selected }: { id: string; text: string; annotations: Map<string, Annotation>; selected: boolean }) {
  const { store } = useApp();
  const [annotation, setAnnotation] = useState<Annotation>(() => annotations.get(id) ?? {});
  const change = (next: Annotation) => {
    // An open editor nobody typed in is not a draft to come back to.
    annotations.set(id, next.draft === (next.note ?? "") ? { ...next, draft: undefined } : next);
    setAnnotation(next);
  };
  const copy = useRef<HTMLParagraphElement>(null), field = useRef<HTMLTextAreaElement>(null);
  const { note, notedAt, draft, underline } = annotation;
  const editing = draft !== undefined, active = selected || editing;
  // A draft restored with the article must not take the focus.
  useLayoutEffect(() => {
    if (!editing || !selected) return;
    field.current?.focus();
    // Focus reveals the field alone; Save and Cancel below it can stay under the phone's tab bar.
    field.current?.closest(".feed-memo")?.scrollIntoView?.({ block: "nearest" });
  }, [editing]);
  useLayoutEffect(() => {
    if (!selected && draft === (note ?? "")) change({ ...annotation, draft: undefined });
  }, [selected]);
  const close = (next: Annotation) => {
    change(next);
    copy.current?.focus();
  };
  const save = () => {
    const text = draft?.trim() || undefined;
    close({ underline, note: text, notedAt: text === note ? notedAt : clock() });
  };
  const mark = () => {
    if (underline) return change({ ...annotation, underline: undefined });
    const selection = window.getSelection();
    if (!copy.current || !selection?.rangeCount || selection.isCollapsed) return;
    const range = selection.getRangeAt(0);
    if (!copy.current.contains(range.commonAncestorContainer)) return;
    const before = range.cloneRange();
    before.setStart(copy.current, 0);
    before.setEnd(range.startContainer, range.startOffset);
    const start = before.toString().length;
    change({ ...annotation, underline: [start, start + range.toString().length] });
  };
  return <section data-paragraph={id} data-selected={active || undefined}>
    <p class="feed-copy" ref={copy} tabIndex={0}>{underline
      ? <>{body.slice(0, underline[0])}<u>{body.slice(...underline)}</u>{body.slice(underline[1])}</>
      : body}</p>
    <div class="feed-memo" data-editing={editing || undefined}>
      {active && <button type="button" onMouseDown={event => event.preventDefault()} onClick={mark}><Glyph path="M7 4v7a5 5 0 0 0 10 0V4M5 20h14" />{underline ? F.unmark : F.mark}</button>}
      <details open={editing}>
        <summary onClick={event => {
          event.preventDefault();
          if (editing) field.current?.focus();
          else change({ ...annotation, draft: note ?? "" });
        }}><NoteIcon />{F.note}</summary>
        <div class="feed-memo-field" hidden={!editing}>
          <textarea ref={field} aria-label={F.note} value={draft ?? note ?? ""} onInput={event => change({ ...annotation, draft: event.currentTarget.value })} />
          {editing && <div>
            <button class="feed-memo-save" type="button" onClick={save}>{W.save}</button>
            <button type="button" onClick={() => close({ underline, note, notedAt })}>{W.cancel}</button>
          </div>}
        </div>
      </details>
      {note && !editing && <div class="feed-comment">
        <PersonMark /><strong>{personName(store)}</strong><time>{notedAt}</time>
        <div>{note}</div>
      </div>}
    </div>
  </section>;
}

function Reader({ article, state }: { article: Article; state: ReadingState }) {
  const { model } = useApp(), reader = useRef<HTMLElement>(null);
  const [selected, select] = useState<string>();
  useDismiss(!!selected, () => select(undefined));
  useLayoutEffect(() => {
    // Selecting on the press would close an empty editor above and move the text before the release. A context menu or
    // another window can swallow the release, so they and the next key end the press too.
    let pressed = false;
    const press = (event: Event) => { pressed = event.type === "mousedown"; };
    const presses = ["mousedown", "mouseup", "dragend", "contextmenu", "keydown"];
    const pick = (event: Event) => {
      if (pressed) return;
      // Save and Cancel leave the page before this runs, so read the path the event was sent along.
      const section = event.composedPath().find((node): node is HTMLElement => node instanceof HTMLElement && !!node.dataset.paragraph);
      select(section && reader.current?.contains(section) ? section.dataset.paragraph : undefined);
    };
    for (const type of presses) document.addEventListener(type, press, true);
    window.addEventListener("blur", press);
    document.addEventListener("click", pick);
    document.addEventListener("focusin", pick);
    return () => {
      for (const type of presses) document.removeEventListener(type, press, true);
      window.removeEventListener("blur", press);
      document.removeEventListener("click", pick);
      document.removeEventListener("focusin", pick);
    };
  }, []);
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
    <div class="sub">{article.source}</div>
    <h2>{article.title}</h2>
    <div class="feed-byline">
      <span class="mark" aria-hidden="true">{Array.from(article.author)[0]}</span><strong>{article.author}</strong>
      <span>{F.published(`${article.day} ${article.time}`)}</span><span>{F.readTime(article.minutes)}</span>
    </div>
    <p class="feed-reason"><AgentMark id={article.agent} /><strong>{agentName(model, article.agent)}</strong><span>{article.reason}</span></p>
    <Cover hero={article.hero} />
    {article.paragraphs.map(p => <Paragraph key={p.id} id={p.id} text={p.text} annotations={annotations} selected={p.id === selected} />)}
    {article.url && /^https?:\/\//i.test(article.url) && <a href={article.url} target="_blank" rel="noopener noreferrer">{F.original}</a>}
  </article>;
}

function useNewPosts(posts: readonly { postedAt: number }[], lastVisit?: number) {
  const latest = posts.reduce((max, item) => Math.max(max, item.postedAt), 0);
  const [seen, setSeen] = useState(lastVisit ?? latest);
  useLayoutEffect(() => { if (!seen && latest) setSeen(latest); }, [latest, seen]);
  return seen && latest > seen ? () => setSeen(latest) : undefined;
}

type FeedItems = { articles: readonly Article[]; feed?: ServiceResult<readonly Article[]>; selected?: string };

function Timeline({ articles, feed, selected }: FeedItems) {
  const { store } = useApp();
  const timeline = useService(store.source.readTimeline, store.refreshes);
  const daily = timeline?.kind === "data" ? timeline.data.posts : [];
  const state = readingState(store);
  const newShares = useNewPosts(articles, state.lastTimeline), newDaily = useNewPosts(daily, state.lastTimeline);
  const posts = useMemo(() => interleave(articles, daily), [articles, daily]);
  const own = store.source.personalPosts ?? [];
  const reads = [[F.articles, feed], [F.posts, timeline]] as const;
  return <FeedList view="timeline" count={own.length + posts.length} empty={missing(feed, timeline)}
    showNew={newShares || newDaily ? () => { state.lastTimeline = undefined; newShares?.(); newDaily?.(); } : undefined}>
    {reads.map(([name, result]) => result?.kind !== "data" && <p class="empty empty-row" key={name}>{name + SEP + missing(result)}</p>)}
    {own.map((post, i) => <article class="feed-post" key={own.length - i}>
      <div class="feed-strand"><PersonMark /><Message message={post} /></div>
    </article>)}
    {posts.map(post => <Post key={`${"title" in post ? "article" : "daily"}:${post.id}`} post={post} selected={selected} />)}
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
    <ListFilters name={F.view} labels={[F.timeline, F.articles]} active={view === "timeline" ? 0 : 1}
      activeRef={active} onPick={(index, keyboard) => switchView(index === 0 ? "timeline" : "articles", keyboard)} />
  </header>;
}

function FeedList({ view, count, empty, children, showNew }: {
  view: FeedView; count: number; empty: string; children: preact.ComponentChildren; showNew?: () => void;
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
    {showNew && <button class="feed-new" type="button" onClick={top}><span>{F.newPosts}</span></button>}
    <div class="feed-scroll" aria-label={F[view]} ref={list} onScroll={event => { state.scroll[view] = event.currentTarget.scrollTop; }}>
      {count ? children : <p class="empty empty-row">{empty}</p>}
    </div>
  </div>;
}

function Articles({ articles, feed, selected }: FeedItems) {
  const { store, wide } = useApp(), state = readingState(store);
  const [lastVisit] = useState(state.lastArticle);
  useLayoutEffect(() => {
    for (const item of articles) state.lastArticle = Math.max(state.lastArticle ?? 0, item.postedAt);
  }, [articles, state]);
  // Opening an article unfolds its day, even one the person folded. After that the day is theirs to fold again.
  const current = useRef<HTMLAnchorElement>(null);
  useLayoutEffect(() => {
    const day = current.current?.closest("details");
    if (day) day.open = true;
  }, [selected]);
  const unseen = (item: Article) => lastVisit !== undefined && item.postedAt > lastVisit;
  const boundary = articles.filter(unseen).at(-1);
  const days: { day: string; items: Article[] }[] = [];
  for (const item of articles) {
    if (days.at(-1)?.day !== item.day) days.push({ day: item.day, items: [] });
    days.at(-1)!.items.push(item);
  }
  return <FeedList view="articles" count={articles.length} empty={missing(feed)}>
    {days.map(({ day, items }, index) => {
      const rows = items.map(item => <div key={item.id}>
        <a class="feed-story" ref={item.id === selected ? current : undefined} href={articleHref(item.id)} onClick={linkClick} aria-current={item.id === selected ? "page" : undefined}>
          <Cover hero={item.hero} />
          <h3>{item.title}</h3>
          <p>{item.summary}</p>
          <span class="sub">{[item.source, item.day].join(SEP)}<AgentMark id={item.agent} />
            {item.shares.map(share => <AgentMark key={share.agent} id={share.agent} />)}
          </span>
        </a>
        {item === boundary && <div class="feed-since">{F.since}</div>}
      </div>);
      const title = <h2 class="feed-day">{day}</h2>;
      if (!wide || index === 0) return <section class="feed-group" key={day}>{title}{rows}</section>;
      return <details class="feed-group" key={day}
        open={state.days.get(day) ?? items.some(item => item.id === selected || unseen(item))}>
        <summary onClick={event => { state.days.set(day, !event.currentTarget.closest("details")!.open); }}>{title}<small>{items.length}</small><span class="feed-unfold">{F.unfold}<ChevronIcon /></span><span class="feed-fold">{F.fold}<ChevronIcon /></span></summary>
        {rows}
      </details>;
    })}
  </FeedList>;
}

function Browse({ view, ...items }: FeedItems & { view: FeedView }) {
  return view === "timeline" ? <Timeline {...items} /> : <Articles {...items} />;
}

function useArticles() {
  const { store } = useApp(), feed = useService(store.source.readFeed, store.refreshes);
  return { feed, articles: useMemo(() => feed?.kind === "data" ? uniqueArticles(feed.data) : [], [feed]) };
}

function closeCompose() {
  if (currentPath().length > 1) back();
  else navigate(parse(location.hash), { replace: true, direction: "pop" });
}

export function FeedTool({ view = rememberedFeedView() }: { view?: FeedView }) {
  const { store, page, wide } = useApp();
  // Real posts need storage and agent access rules from #2173.
  if (!store.source.personalPosts) return null;
  if (wide && page === "compose") return <span id="feed-publish" />;
  if (wide && view === "articles") return null;
  return <button class={wide ? "feed-write" : "text-button"} type="button" onClick={() => openPage("compose")}>
    {wide && <Glyph path="M12 4H4v16h16v-8M9 15l.7-3.2L18.5 3 21 5.5l-8.8 8.8z" />}{F.compose}
  </button>;
}

function Compose({ posts }: { posts: PersonalPost[] }) {
  const { store, wide } = useApp();
  const [text, setText] = useState(""), [photo, setPhoto] = useState<File>();
  const [toolbar, setToolbar] = useState<HTMLElement | null>(null);
  useLayoutEffect(() => { if (wide) setToolbar(document.getElementById("feed-publish")); }, [wide]);
  const input = useRef<HTMLInputElement>(null), field = useRef<HTMLTextAreaElement>(null);
  // On a phone the focus would raise the keyboard during the page push.
  useLayoutEffect(() => { if (wide) field.current?.focus(); }, []);
  const long = text.length > POST_LIMIT, blocked = long || (!text.trim() && !photo);
  useDismiss(wide, closeCompose);
  function publish() {
    if (blocked) return;
    posts.unshift({ text: text.trim(), photo, time: clock() });
    const state = readingState(store);
    state.scroll.timeline = 0;
    state.lastTimeline = undefined;
    navigate({ name: "feed", view: "timeline" }, { direction: "pop" });
  }
  const send = <button class="settings-save feed-send" form="feed-compose" type="submit" disabled={blocked}>{F.publish}</button>;
  const form = <form id="feed-compose" class="feed-compose" onSubmit={event => { event.preventDefault(); publish(); }}>
    <div class="feed-author"><PersonMark /><strong>{personName(store)}</strong><span class="sub">{F.destination}</span></div>
    <label class="feed-field">
      <textarea ref={field} aria-label={F.compose} aria-describedby="feed-count" aria-invalid={long} placeholder={F.placeholder} rows={4} value={text} onInput={event => setText(event.currentTarget.value)} />
      <span id="feed-count" class={long ? "feed-count is-over" : "feed-count"}>{text.length} / {POST_LIMIT}</span>
    </label>
    <input hidden type="file" ref={input} accept="image/*" onChange={event => {
      const file = event.currentTarget.files?.[0];
      if (file?.type.startsWith("image/")) setPhoto(file);
      event.currentTarget.value = "";
    }} />
    <button class="text-button feed-add-photo" type="button" onClick={() => input.current?.click()}><Glyph path="M4 5h16v14H4zM4 16l5-5 4 4 3-3 4 4M15.5 9h.01" />{F.photo}</button>
    {photo && <div class="feed-preview">
      <Photo file={photo} />
      <button class="talk-thumb-remove" type="button" aria-label={W.talkRemoveReference(F.photo)} onClick={() => setPhoto(undefined)}><CloseIcon /></button>
    </div>}
  </form>;
  return wide ? <>{toolbar && createPortal(send, toolbar)}{form}</>
    : <PhonePage title={F.compose} testid="feed-compose" onBack={closeCompose} tools={send}>{form}</PhonePage>;
}

export function FeedScreen({ view = rememberedFeedView() }: { view?: FeedView }) {
  const { store, page } = useApp(), items = useArticles();
  return page === "compose" && store.source.personalPosts
    ? <Compose posts={store.source.personalPosts} />
    : <Browse view={view} {...items} />;
}

export function FeedArticle({ id }: { id: string }) {
  const { store, wide } = useApp(), state = readingState(store);
  const items = useArticles(), article = items.articles.find(item => item.id === id);
  return <div class="feed-reading" data-testid="screen-feed-article">
    {article ? <>
      {wide && <Browse view={state.view} {...items} selected={id} />}
      <Reader key={id} article={article} state={state} />
    </> : <p class="empty">{items.feed?.kind === "data" ? W.notFound : missing(items.feed)}</p>}
  </div>;
}
