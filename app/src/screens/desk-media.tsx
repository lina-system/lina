import { useEffect, useRef, useState } from "preact/hooks";

export type Content = Blob | string;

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

const BARS = 240;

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

export function VideoPreview({ content }: { content: Content }) {
  const src = useAddress(content);
  return src ? <video class="desk-video" controls playsinline preload="metadata" src={src} /> : null;
}
