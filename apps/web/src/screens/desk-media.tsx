import { createContext } from "preact";
import { useContext, useEffect, useRef, useState } from "preact/hooks";
import { readJsonError } from "../../../client/src/data/http-source";
import { W } from "../../../client/src/words";

export type Content = Blob | string;
export const RetryPreview = createContext<(() => void) | null>(null);
type Forbidden = "expired" | "refused" | "forbidden";
export type PreviewState = "loading" | "drawn" | "failed" | "missing" | "no-url" | Forbidden;

export function readFailure(error: unknown): "missing" | "failed" | Forbidden {
  if (!error || typeof error !== "object" || !("status" in error)) return "failed";
  if (error.status === 403) {
    const code = "code" in error ? error.code : null;
    if (code === "address_expired") return "expired";
    if (code === "address_refused") return "refused";
    return "forbidden";
  }
  return error.status === 404 || error.status === 410 ? "missing" : "failed";
}

export function PreviewStatus({ state }: { state: PreviewState }) {
  const reload = useContext(RetryPreview);
  if (state === "drawn") return null;
  if (state === "loading") return <p class="empty">{W.loading}</p>;
  if (state === "refused" || state === "forbidden") return <p class="empty">{state === "refused" ? W.fileRefused : W.readFailed()}</p>;
  const message = { "no-url": W.missingFileUrl, missing: W.notFound, expired: W.fileExpired, failed: W.readFailed() }[state];
  return <p class="empty">{message} {reload && <button type="button" class="text-button" onClick={reload}>{W.retry}</button>}</p>;
}

export function fetchContent(content: Content): Promise<Blob | Response> {
  return typeof content === "string" ? download(content) : Promise.resolve(content);
}

export async function download(url: string, options?: Pick<RequestInit, "headers" | "signal">): Promise<Response> {
  const response = await fetch(url, { ...options, credentials: "omit" });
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
  const [peaks, setPeaks] = useState<Float32Array | null>(null), [played, setPlayed] = useState(0), [failed, setFailed] = useState(false);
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
