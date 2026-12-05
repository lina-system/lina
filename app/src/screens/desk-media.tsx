import { useEffect, useRef, useState } from "preact/hooks";

/** A file's contents: its own bytes, or the address a large file is read from. */
export type Content = Blob | string;

/** An address a media or image element can load the contents from: the large file's own, or one made for its bytes. */
export function useAddress(content: Content): string | null {
  const [url, setUrl] = useState<string | null>(typeof content === "string" ? content : null);
  useEffect(() => {
    if (typeof content === "string") {
      setUrl(content);
      return;
    }
    const made = URL.createObjectURL(content);
    setUrl(made);
    return () => URL.revokeObjectURL(made);
  }, [content]);
  return url;
}

/** How many bars the waveform is drawn with, whatever its width. */
const BARS = 240;

/** The loudest sample of each of BARS equal spans, across every channel, from 0 to 1. */
async function peaksOf(blob: Blob): Promise<Float32Array> {
  const audio = await new OfflineAudioContext(1, 1, 44100).decodeAudioData(await blob.arrayBuffer());
  const peaks = new Float32Array(BARS);
  const span = Math.max(1, Math.floor(audio.length / BARS));
  for (let channel = 0; channel < audio.numberOfChannels; channel += 1) {
    const samples = audio.getChannelData(channel);
    for (let bar = 0; bar < BARS; bar += 1) {
      for (let at = bar * span, end = Math.min(at + span, samples.length); at < end; at += 1) {
        const level = Math.abs(samples[at]);
        if (level > peaks[bar]) peaks[bar] = level;
      }
    }
  }
  const loudest = Math.max(...peaks) || 1;
  return peaks.map((peak) => peak / loudest);
}

/**
 * An audio file (lina-app#392): its waveform, drawn from its decoded samples, the played part in the accent colour and
 * a tap seeking there, above the browser's own player. A large file read from its address has the player only.
 */
export function AudioPreview({ content }: { content: Content }) {
  const src = useAddress(content);
  const player = useRef<HTMLAudioElement>(null);
  const wave = useRef<HTMLCanvasElement>(null);
  const [peaks, setPeaks] = useState<Float32Array | null>(null);
  const [played, setPlayed] = useState(0);
  useEffect(() => {
    setPeaks(null);
    if (typeof content === "string") return;
    let live = true;
    void peaksOf(content).then(
      (found) => live && setPeaks(found),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [content]);
  useEffect(() => {
    const canvas = wave.current;
    if (!canvas || !peaks) return;
    const style = getComputedStyle(canvas);
    canvas.width = Math.round(canvas.clientWidth * devicePixelRatio);
    canvas.height = Math.round(canvas.clientHeight * devicePixelRatio);
    const draw = canvas.getContext("2d")!;
    const bar = canvas.width / BARS;
    const middle = canvas.height / 2;
    peaks.forEach((peak, index) => {
      draw.fillStyle = (index + 0.5) / BARS <= played ? style.getPropertyValue("--accent") : style.color;
      const half = Math.max(devicePixelRatio, peak * middle);
      draw.fillRect(index * bar, middle - half, Math.max(1, bar - devicePixelRatio), half * 2);
    });
  }, [peaks, played]);
  const seek = (event: MouseEvent) => {
    const audio = player.current!;
    const canvas = event.currentTarget as HTMLCanvasElement;
    if (Number.isFinite(audio.duration)) audio.currentTime = (event.offsetX / canvas.clientWidth) * audio.duration;
  };
  const progress = () => {
    const audio = player.current!;
    setPlayed(audio.duration ? audio.currentTime / audio.duration : 0);
  };
  return (
    <div class="desk-audio">
      {peaks ? <canvas class="desk-wave" ref={wave} aria-hidden="true" onClick={seek} /> : null}
      {src ? <audio ref={player} controls preload="metadata" src={src} onTimeUpdate={progress} onSeeked={progress} /> : null}
    </div>
  );
}

/** A video (lina-app#392), played in place by the browser's own player. */
export function VideoPreview({ content }: { content: Content }) {
  const src = useAddress(content);
  return src ? <video class="desk-video" controls playsinline preload="metadata" src={src} /> : null;
}
