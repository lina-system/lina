// The player of a view's audio file. The file, its waveform and its failure are the Desk's own AudioPreview; this reads
// and drives that media element, so the length, position and speed shown are the ones the element reports.
import { useEffect, useRef, useState } from "preact/hooks";
import { AudioPreview, type Content } from "../screens/desk-media";
import { PLAYER_WORD } from "../../../client/src/views/view-words";
import { AUTOMATION } from "../../../client/src/words";
import { PauseIcon, PlayIcon, RewindIcon, SoundIcon } from "./view-icons";

const RATES = [1, 1.25, 1.5, 2, 0.75];
const EVENTS = ["loadedmetadata", "durationchange", "timeupdate", "seeked", "play", "pause", "ended", "ratechange"];
/** WebKit on Linux fails the whole file on a seek to its exact length, so the end is reached this many seconds before it. */
const END = 0.01;
const atEnd = (a: HTMLMediaElement) => a.currentTime >= a.duration - 2 * END;
export const length = (seconds: number) => {
  const s = Math.floor(seconds), minutes = Math.floor(s / 60) % 60, hours = Math.floor(s / 3600);
  return `${hours ? `${hours}:${String(minutes).padStart(2, "0")}` : minutes}:${String(s % 60).padStart(2, "0")}`;
};
type Playing = { readonly time: number; readonly duration: number | null; readonly playing: boolean; readonly rate: number };

export function AudioTake({ content, name, about, onRead }: { content: Content; name: string; about: string | null; onRead?: (now: { duration: number | null; playing: boolean }) => void }) {
  const box = useRef<HTMLDivElement>(null), [now, setNow] = useState<Playing>({ time: 0, duration: null, playing: false, rate: 1 }), [broken, setBroken] = useState(false);
  const media = () => box.current?.querySelector("audio") ?? null;
  useEffect(() => {
    const el = box.current!;
    const read = () => { const a = media(); if (a) setNow({ time: atEnd(a) ? a.duration : a.currentTime, duration: Number.isFinite(a.duration) ? a.duration : null, playing: !a.paused, rate: a.playbackRate }); };
    const fail = () => setBroken(true);
    // Media events do not bubble; the capture phase still passes the box.
    for (const event of EVENTS) el.addEventListener(event, read, true);
    el.addEventListener("error", fail, true);
    return () => { for (const event of EVENTS) el.removeEventListener(event, read, true); el.removeEventListener("error", fail, true); };
  }, []);
  useEffect(() => { onRead?.({ duration: now.duration, playing: now.playing }); }, [now.duration, now.playing]);
  const seek = (to: number) => { const a = media(); if (a) a.currentTime = Math.max(0, Math.min(to, a.duration - END)); };
  const toggle = () => { const a = media(); if (!a) return; if (a.paused && atEnd(a)) a.currentTime = 0; if (a.paused) void a.play().catch(() => setNow((n) => ({ ...n, playing: false }))); else a.pause(); };
  const faster = () => { const a = media(); if (a) a.playbackRate = RATES[(RATES.indexOf(a.playbackRate) + 1) % RATES.length]; };
  const { time, duration, playing, rate } = now;
  return (
    <div class="view-player" data-testid="view-player">
      <div class="view-player-head">
        <span class="view-player-mark"><SoundIcon /></span>
        <span class="view-take-name"><b>{name}</b>{about ? <small>{about}</small> : null}</span>
      </div>
      <div class="view-wave" ref={box} style={{ "--played": duration ? time / duration : 0 }}>
        <AudioPreview content={content} bars={60} />
        {broken ? null : <input type="range" aria-label={name} aria-valuetext={length(time)} min={0} max={duration ?? 0} step={1} value={time} disabled={duration === null} onInput={(e) => seek(Number(e.currentTarget.value))} />}
      </div>
      {broken ? null : (
        <div class="view-player-foot">
          <span data-testid="view-player-at">{length(time)}</span>
          <span class="view-player-keys">
            <button type="button" class="view-back" aria-label={PLAYER_WORD.back} title={PLAYER_WORD.back} disabled={duration === null} onClick={() => seek(time - 15)}><RewindIcon /><span>15</span></button>
            <button type="button" class="view-play" aria-label={playing ? AUTOMATION.pause : PLAYER_WORD.play} title={playing ? AUTOMATION.pause : PLAYER_WORD.play} onClick={toggle}>{playing ? <PauseIcon /> : <PlayIcon />}</button>
            <button type="button" class={`view-rate${rate === 1 ? "" : " is-set"}`} aria-label={PLAYER_WORD.rate(rate)} title={PLAYER_WORD.rate(rate)} onClick={faster}><span>{rate}×</span></button>
          </span>
          <span data-testid="view-player-left">{duration === null ? "" : `-${length((duration - time) / rate)}`}</span>
        </div>
      )}
    </div>
  );
}
