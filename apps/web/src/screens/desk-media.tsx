import { createContext } from "preact";
import { useContext, useEffect, useRef, useState } from "preact/hooks";
import { readJsonError } from "../../../client/src/data/http-source";
import { W } from "../../../client/src/words";
import { CloseIcon, FileIcon } from "../ui/icons";
import { RetryIcon } from "./desk-icons";

export type Content = Blob | string;
export const RetryPreview = createContext<(() => void) | null>(null);
type Forbidden = "expired" | "refused" | "forbidden";
export type PreviewState = "loading" | "drawn" | "failed" | "offline" | "missing" | "no-url" | Forbidden;

export function readFailure(error: unknown): "missing" | "failed" | "offline" | Forbidden {
  if (!error || typeof error !== "object" || !("status" in error)) return "failed";
  if (error.status === 403) {
    const code = "code" in error ? error.code : null;
    if (code === "address_expired") return "expired";
    if (code === "address_refused") return "refused";
    return "forbidden";
  }
  if (error.status === 0) return "offline";
  return error.status === 404 || error.status === 410 ? "missing" : "failed";
}

/** What the Desk could not read. A window draws it as a card; a phone keeps the line and hides the marks. */
export function DeskFailure({ message, retry }: { message: string; retry?: () => void }) {
  return <p class="empty desk-failure" role="status"><span class="desk-failure-mark" aria-hidden="true"><FileIcon /><CloseIcon /></span>{message} {retry && <button type="button" class="text-button" onClick={retry}><RetryIcon />{W.retry}</button>}</p>;
}

export function PreviewStatus({ state }: { state: PreviewState }) {
  const reload = useContext(RetryPreview);
  if (state === "drawn") return null;
  if (state === "loading") return <p class="empty">{W.loading}</p>;
  const message = { "no-url": W.missingFileUrl, missing: W.notFound, expired: W.fileExpired, failed: W.readFailed(), offline: W.offline, refused: W.fileRefused, forbidden: W.readFailed() }[state];
  if (!reload) return <p class="empty">{message}</p>;
  return <DeskFailure message={message} retry={state === "refused" || state === "forbidden" ? undefined : reload} />;
}

export function fetchContent<T>(content: Content, read: (from: Blob | Response) => Promise<T>): Promise<T> {
  return typeof content === "string" ? download(content, read) : read(content);
}

/** `read` takes the answer in the form its caller needs, and a connection lost halfway is named like one lost at the start. */
export async function download<T>(url: string, read: (response: Response) => Promise<T>, options?: Pick<RequestInit, "headers" | "signal">): Promise<T> {
  const lost = (error: unknown): never => {
    // A browser reports a refused address and a lost connection alike, so only a device that is offline is called that.
    throw navigator.onLine || options?.signal?.aborted ? error : Object.assign(new Error(W.offline), { status: 0 });
  };
  const response = await fetch(url, { ...options, credentials: "omit" }).catch(lost);
  if (!response.ok) {
    const code = response.status === 403 ? (await readJsonError(response)).code : null;
    throw Object.assign(new Error(String(response.status)), { status: response.status, code });
  }
  return read(response).catch(lost);
}

/** Why a picture, a sound or a video broke: its element gives no reason, and only one read from an address needs a connection. */
export const mediaFailure = (content: Content) => (typeof content === "string" && !navigator.onLine ? "offline" : "failed");
type MediaFailure = ReturnType<typeof mediaFailure>;

export function useAddress(content: Content): string | null {
  const [url, setUrl] = useState<string | null>(typeof content === "string" ? content : null);
  useEffect(() => {
    if (typeof content === "string") { setUrl(content); return; }
    const made = URL.createObjectURL(content);
    setUrl(made);
    return () => URL.revokeObjectURL(made);
  }, [content]);
  return url;
}

const BARS = 240;

async function peaksOf(blob: Blob, bars: number): Promise<Float32Array> {
  const audio = await new OfflineAudioContext(1, 1, 44100).decodeAudioData(await blob.arrayBuffer()), peaks = new Float32Array(bars), span = Math.max(1, Math.floor(audio.length / bars));
  for (let c = 0; c < audio.numberOfChannels; c += 1) {
    const samples = audio.getChannelData(c);
    for (let b = 0; b < bars; b += 1) for (let at = b * span, end = Math.min(at + span, samples.length); at < end; at += 1) peaks[b] = Math.max(peaks[b], Math.abs(samples[at]));
  }
  const loudest = Math.max(...peaks) || 1;
  return peaks.map((p) => p / loudest);
}

/** `bars` below the default draws that many wide bars with round ends. */
export function AudioPreview({ content, bars = BARS }: { content: Content; bars?: number }) {
  const src = useAddress(content), player = useRef<HTMLAudioElement>(null), wave = useRef<HTMLCanvasElement>(null);
  const [peaks, setPeaks] = useState<Float32Array | null>(null), [played, setPlayed] = useState(0), [failure, setFailure] = useState<MediaFailure | null>(null);
  useEffect(() => {
    setPeaks(null);
    if (typeof content === "string") return;
    let live = true;
    void peaksOf(content, bars).then((found) => live && setPeaks(found), () => undefined);
    return () => { live = false; };
  }, [content, bars]);
  useEffect(() => {
    const canvas = wave.current;
    if (!canvas || !peaks) return;
    const style = getComputedStyle(canvas);
    canvas.width = Math.round(canvas.clientWidth * devicePixelRatio); canvas.height = Math.round(canvas.clientHeight * devicePixelRatio);
    const draw = canvas.getContext("2d")!, bar = canvas.width / bars, middle = canvas.height / 2, wide = bars < BARS, gap = (wide ? 2 : 1) * devicePixelRatio;
    peaks.forEach((peak, i) => {
      draw.fillStyle = (i + 0.5) / bars <= played ? style.getPropertyValue("--accent") : style.color;
      const half = Math.max((wide ? 1.5 : 1) * devicePixelRatio, peak * middle), width = Math.max(1, bar - gap);
      draw.beginPath();
      draw.roundRect(i * bar, middle - half, width, half * 2, wide ? Math.min(gap, width / 2) : 0);
      draw.fill();
    });
  }, [peaks, played]);
  const seek = (e: MouseEvent) => { const a = player.current!; if (Number.isFinite(a.duration)) a.currentTime = (e.offsetX / (e.currentTarget as HTMLCanvasElement).clientWidth) * a.duration; };
  // A playing element still reports its place once after it left the page, when the ref no longer holds it.
  const progress = (e: { readonly currentTarget: HTMLAudioElement }) => { const a = e.currentTarget; setPlayed(a.duration ? a.currentTime / a.duration : 0); };
  if (failure) return <PreviewStatus state={failure} />;
  return (
    <div class="desk-audio">
      {peaks ? <canvas class="desk-wave" ref={wave} aria-hidden="true" onClick={seek} /> : null}
      {src ? <audio ref={player} controls preload="metadata" src={src} onError={() => setFailure(mediaFailure(content))} onTimeUpdate={progress} onSeeked={progress} /> : null}
    </div>
  );
}

export function VideoPreview({ content }: { content: Content }) {
  const src = useAddress(content), [failure, setFailure] = useState<MediaFailure | null>(null);
  if (failure) return <PreviewStatus state={failure} />;
  return src ? <video class="desk-video" controls playsinline preload="metadata" src={src} onError={() => setFailure(mediaFailure(content))} /> : null;
}
