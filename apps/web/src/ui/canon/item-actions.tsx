import type { ComponentChildren } from "preact";
import { useLayoutEffect, useRef } from "preact/hooks";
import { VIEW_WORD, W } from "../../../../client/src/words";
import { FileIcon } from "../icons";
import { PhonePage } from "../phone-page";
import { onBackdrop, useMedia } from "../parts";
import "./canon.css";

export interface ItemPreview {
  source: string;
  title: string;
  firstLine: string;
  thumbnailUrl?: string;
}

export interface ShareAgent {
  id: string;
  name: string;
  face: ComponentChildren;
}

const PATHS = {
  reply: "M4 20l1-5a9 8 0 1 1 4 4z",
  react: "M12 21 3 12C-3 4 7-1 12 6c5-7 15-2 9 6Z",
  share: "M5 10H3v11h18V10h-2M12 15V2m-5 5 5-5 5 5",
  more: "M4 12h.5M12 12h.5M20 12h.5",
  copy: "M8 8h12v13H8zM4 16H3V3h12v1",
  save: "M2 8V6q0-2 2-2h6l3 3h7q2 0 2 2v9q0 2-2 2H4q-2 0-2-2V8h20",
  todo: "M20 12v6a3 3 0 0 1-3 3H6a3 3 0 0 1-3-3V7a3 3 0 0 1 3-3h9 M8 11l4 4 9-11",
};

function Glyph({ name }: { name: keyof typeof PATHS }) {
  return (
    <svg class={`canon-icon canon-icon-${name}`} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false">
      <path d={PATHS[name]} />
    </svg>
  );
}

export interface ItemActionsProps {
  replies?: number;
  reactions?: number;
  shares?: number;
  reacted?: boolean;
  shareOpen?: boolean;
  moreOpen?: boolean;
  onReply: () => void;
  onReact: () => void;
  onShare: (anchor: HTMLButtonElement) => void;
  onMore: () => void;
}

interface TodoActionsProps {
  onOriginal: () => void;
  onDone?: () => void;
  onReply: () => void;
  replyLabel: string;
}

export function ItemActions(props: ItemActionsProps | TodoActionsProps) {
  if ("onOriginal" in props) {
    return (
      <div class="canon-actions">
        <button type="button" onClick={props.onOriginal}>{VIEW_WORD.originals}</button>
        {props.onDone ? <button type="button" onClick={props.onDone} data-testid="todo-done">{W.done}</button> : null}
        <button type="button" onClick={props.onReply} data-testid="todo-talk"><Glyph name="reply" />{props.replyLabel}</button>
      </div>
    );
  }
  const { replies = 0, reactions = 0, shares = 0, reacted = false, shareOpen = false, moreOpen = false, onReply, onReact, onShare, onMore } = props;
  return (
    <div class="canon-actions">
      <button type="button" aria-label={W.reply} onClick={onReply}><Glyph name="reply" />{replies}</button>
      <button type="button" aria-label={W.react} aria-pressed={reacted} onClick={onReact}><Glyph name="react" />{reactions}</button>
      <button type="button" aria-label={W.share} aria-haspopup="dialog" aria-expanded={shareOpen} onClick={(e) => onShare(e.currentTarget)}><Glyph name="share" />{shares || null}</button>
      <button type="button" aria-label={W.moreActions} aria-expanded={moreOpen} onClick={onMore}><Glyph name="more" /></button>
    </div>
  );
}

export function ReferenceCard({ item, onOpen }: { item: ItemPreview; onOpen: () => void }) {
  return (
    <button type="button" class="canon-ref" onClick={onOpen}>
      <span class="canon-ref-text">
        <small>{item.source}</small>{" "}
        <strong>{item.title}</strong>{" "}
        <span class="canon-ref-line">{item.firstLine}</span>
      </span>
      {item.thumbnailUrl ? <img src={item.thumbnailUrl} alt="" /> : null}
    </button>
  );
}

export interface ShareSheetProps {
  item: ItemPreview;
  anchor: HTMLElement;
  agents: readonly ShareAgent[];
  onSend: (agentId: string) => void;
  onCopyLink: () => void;
  onSave: () => void;
  onTodo: () => void;
  onClose: () => void;
}

const GAP = 8;
const EDGE = 12;

function positionDesktopPopover(dialog: HTMLElement, anchor: HTMLElement) {
  const at = anchor.getBoundingClientRect();
  const size = dialog.getBoundingClientRect();
  const left = Math.min(innerWidth - size.width - EDGE, Math.max(EDGE, (at.left + at.right - size.width) / 2));
  const limit = innerHeight - size.height - EDGE;
  const below = at.bottom + GAP;
  const top = below <= limit ? below : Math.max(EDGE, Math.min(limit, at.top - size.height - GAP));
  dialog.style.setProperty("--share-left", `${left}px`);
  dialog.style.setProperty("--share-top", `${top}px`);
}

export function ShareSheet({ item, anchor, agents, onSend, onCopyLink, onSave, onTodo, onClose }: ShareSheetProps) {
  const ref = useRef<HTMLDialogElement>(null), wide = useMedia("(min-width: 901px)", innerWidth > 900);

  useLayoutEffect(() => {
    if (!wide) return;
    const dialog = ref.current!;
    dialog.showModal();
    return () => {
      dialog.close();
      anchor.focus();
    };
  }, [anchor, wide]);

  useLayoutEffect(() => {
    if (!wide) return;
    const reposition = () => positionDesktopPopover(ref.current!, anchor);
    reposition();
    addEventListener("resize", reposition);
    return () => removeEventListener("resize", reposition);
  }, [anchor, item, agents, wide]);

  const choose = (action: () => void) => () => {
    onClose();
    action();
  };

  const content = <>
      <div class="canon-preview">
        {item.thumbnailUrl ? <img src={item.thumbnailUrl} alt="" /> : <FileIcon />}
        <strong>{item.title}</strong>
        <small>{item.source}</small>
      </div>
      <div class="canon-faces">
        {agents.map((agent) => (
          <button type="button" key={agent.id} onClick={choose(() => onSend(agent.id))}>
            <span class="canon-face" aria-hidden="true">{agent.face}</span>
            {agent.name}
          </button>
        ))}
      </div>
      <div class="canon-share-actions">
        <button type="button" onClick={choose(onCopyLink)}><Glyph name="copy" />{W.copyLink}</button>
        <button type="button" onClick={choose(onSave)}><Glyph name="save" />{W.saveToDesk}</button>
        <button type="button" onClick={choose(onTodo)}><Glyph name="todo" />{W.addToTodo}</button>
      </div>
  </>;
  if (!wide) return <PhonePage title={W.share} testid="share-page" onBack={onClose} bodyClass="canon-share-page">{content}</PhonePage>;
  return (
    <dialog
      ref={ref}
      class="canon-share"
      aria-label={W.share}
      onClick={(e) => { if (onBackdrop(ref.current, e)) onClose(); }}
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      {content}
    </dialog>
  );
}
