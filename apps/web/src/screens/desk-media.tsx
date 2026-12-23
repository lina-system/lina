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

export function fetchContent(content: Content): Promise<Blob | Response> {
  return typeof content === "string" ? download(content) : Promise.resolve(content);
}

export async function download(url: string, options?: Pick<RequestInit, "headers" | "signal">): Promise<Response> {
  const response = await fetch(url, { ...options, credentials: "omit" }).catch((error: unknown) => {
    // A browser reports a refused address and a lost connection alike, so only a device that is offline is called that.
    throw navigator.onLine || options?.signal?.aborted ? error : Object.assign(new Error(W.offline), { status: 0 });
  });
  if (!response.ok) {
    const code = response.status === 403 ? (await readJsonError(response)).code : null;
    throw Object.assign(new Error(String(response.status)), { status: response.status, code });
  }
  return response;
}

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

async function peaksOf(blob: Blob): Promise<Float32Array> {
  const audio = await new OfflineAudioContext(1, 1, 44100).decodeAudioData(await blob.arrayBuffer()), peaks = new Float32Array(BARS), span = Math.max(1, Math.floor(audio.length / BARS));
  for (let c = 0; c < audio.numberOfChannels; c += 1) {
    const samples = audio.getChannelData(c);
    for (let b = 0; b < BARS; b += 1) for (let at = b * span, end = Math.min(at + span, samples.length); at < end; at += 1) peaks[b] = Math.max(peaks[b], Math.abs(samples[at]));
  }
  const loudest = Math.max(...peaks) || 1;
  return peaks.map((p) => p / loudest);
}

export function AudioPreview({ content }: { content: Content }) {
  const src = useAddress(content), player = useRef<HTMLAudioElement>(null), wave = useRef<HTMLCanvasElement>(null);
  const [peaks, setPeaks] = useState<Float32Array | null>(null), [played, setPlayed] = useState(0), [failed, setFailed] = useState(false);
  useEffect(() => {
    setPeaks(null);
    if (typeof content === "string") return;
    let live = true;
    void peaksOf(content).then((found) => live && setPeaks(found), () => undefined);
    return () => { live = false; };
  }, [content]);
  useEffect(() => {
    const canvas = wave.current;
    if (!canvas || !peaks) return;
    const style = getComputedStyle(canvas);
    canvas.width = Math.round(canvas.clientWidth * devicePixelRatio); canvas.height = Math.round(canvas.clientHeight * devicePixelRatio);
    const draw = canvas.getContext("2d")!, bar = canvas.width / BARS, middle = canvas.height / 2;
    peaks.forEach((peak, i) => {
      draw.fillStyle = (i + 0.5) / BARS <= played ? style.getPropertyValue("--accent") : style.color;
      const half = Math.max(devicePixelRatio, peak * middle);
      draw.fillRect(i * bar, middle - half, Math.max(1, bar - devicePixelRatio), half * 2);
    });
  }, [peaks, played]);
  const seek = (e: MouseEvent) => { const a = player.current!; if (Number.isFinite(a.duration)) a.currentTime = (e.offsetX / (e.currentTarget as HTMLCanvasElement).clientWidth) * a.duration; };
  const progress = () => { const a = player.current!; setPlayed(a.duration ? a.currentTime / a.duration : 0); };
  if (failed) return <PreviewStatus state="failed" />;
  return (
    <div class="desk-audio">
      {peaks ? <canvas class="desk-wave" ref={wave} aria-hidden="true" onClick={seek} /> : null}
      {src ? <audio ref={player} controls preload="metadata" src={src} onError={() => setFailed(true)} onTimeUpdate={progress} onSeeked={progress} /> : null}
    </div>
  );
}

export function VideoPreview({ content }: { content: Content }) {
  const src = useAddress(content), [failed, setFailed] = useState(false);
  if (failed) return <PreviewStatus state="failed" />;
  return src ? <video class="desk-video" controls playsinline preload="metadata" src={src} onError={() => setFailed(true)} /> : null;
}
