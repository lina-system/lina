import { createContext } from "preact";
import { useContext, useEffect, useRef, useState } from "preact/hooks";
import { W } from "../words";

export type Content = Blob | string;
export const RetryPreview = createContext<(() => void) | null>(null);
export type PreviewState = "loading" | "drawn" | "failed" | "missing" | "no-url";

export function readFailure(error: unknown): "missing" | "failed" {
  const status = error && typeof error === "object" && "status" in error ? error.status : null;
  return status === 404 || status === 410 ? "missing" : "failed";
}

export function PreviewStatus({ state }: { state: PreviewState }) {
  const reload = useContext(RetryPreview);
  if (state === "drawn") return null;
  if (state === "loading") return <p class="empty">{W.loading}</p>;
  const message = state === "no-url" ? W.missingFileUrl : state === "missing" ? W.notFound : W.readFailed();
  return <p class="empty">{message} {reload && <button type="button" class="text-button" onClick={reload}>{W.retry}</button>}</p>;
}

export async function fetchContent(content: Content): Promise<Blob | Response> {
  if (typeof content !== "string") return content;
  const response = await fetch(content, { credentials: "omit" });
  if (!response.ok) throw Object.assign(new Error(String(response.status)), { status: response.status });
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
