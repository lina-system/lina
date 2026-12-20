// The glass of the chat's floating layer (lina#669): the composer and the docked approval card. Adapted from
// shuding/liquid-glass (MIT, Shu Ding, LICENSES/liquid-glass-shuding-MIT.txt): a displacement map drawn on a canvas and
// fed to an SVG feDisplacementMap, used in the pane's backdrop-filter so the edges bend what passes behind them. The rim
// and the highlight follow rdev/liquid-glass-react (MIT, Max Rovensky, LICENSES/liquid-glass-react-MIT.txt). Only
// Chromium takes an SVG filter in backdrop-filter; WebKit (Safari, iPhone) gets the blur, the rim and the highlight
// (docs/licenses.md, docs/design/chat.md).
import { useLayoutEffect, useRef, useState } from "preact/hooks";

const REFRACT_PX = 12, EDGE_PX = 20;
let made = 0;

export const refracts = typeof navigator !== "undefined" && /Chrome\//.test(navigator.userAgent) && !/CriOS|EdgiOS/.test(navigator.userAgent);

const smoothStep = (t: number) => { const x = Math.max(0, Math.min(1, t)); return x * x * (3 - 2 * x); };

/** Red and green push each pixel toward the pane's centre, the more the nearer it is to the rounded edge. */
function displacementMap(width: number, height: number, radius: number): string {
  const canvas = document.createElement("canvas"), context = canvas.getContext("2d");
  if (!context) return "";
  canvas.width = width; canvas.height = height;
  const data = new Uint8ClampedArray(width * height * 4), hw = width / 2, hh = height / 2, r = Math.min(radius, hw, hh);
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const px = x + 0.5 - hw, py = y + 0.5 - hh, qx = Math.abs(px) - (hw - r), qy = Math.abs(py) - (hh - r);
      const inside = Math.min(Math.max(qx, qy), 0) + Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) - r;
      let nx = 0, ny = 0;
      if (qx > 0 && qy > 0) { const l = Math.hypot(qx, qy) || 1; nx = (qx / l) * Math.sign(px); ny = (qy / l) * Math.sign(py); }
      else if (qx > qy) nx = Math.sign(px); else ny = Math.sign(py);
      const pull = 1 - smoothStep(-inside / EDGE_PX), i = (y * width + x) * 4;
      data[i] = (0.5 - (nx * pull) / 2) * 255; data[i + 1] = (0.5 - (ny * pull) / 2) * 255; data[i + 3] = 255;
    }
  }
  context.putImageData(new ImageData(data, width, height), 0, 0);
  return canvas.toDataURL();
}

/**
 * Put inside the pane (an element with the class `glass`): draws its rim and highlight and, in Chromium, gives the pane
 * the refraction through `--glass-refract`, which chat.css adds to the blur.
 */
export function Glass({ radius }: { radius: number }) {
  const rim = useRef<HTMLSpanElement>(null), [id] = useState(() => `glass-${(made += 1)}`), [map, setMap] = useState<{ w: number; h: number; href: string } | null>(null);
  useLayoutEffect(() => {
    const pane = rim.current?.parentElement;
    if (!pane || !refracts || typeof ResizeObserver === "undefined") return;
    let frame = 0;
    const read = () => {
      const w = pane.offsetWidth, h = pane.offsetHeight;
      cancelAnimationFrame(frame);
      if (w && h) frame = requestAnimationFrame(() => setMap((was) => (was && was.w === w && was.h === h ? was : { w, h, href: displacementMap(w, h, radius) })));
    };
    read();
    const observer = new ResizeObserver(read);
    observer.observe(pane);
    return () => { observer.disconnect(); cancelAnimationFrame(frame); };
  }, [radius]);
  useLayoutEffect(() => {
    const pane = rim.current?.parentElement;
    if (!pane) return;
    if (map?.href) pane.style.setProperty("--glass-refract", `url(#${id})`);
    return () => pane.style.removeProperty("--glass-refract");
  }, [map, id]);
  return (
    <>
      {map?.href ? (
        <svg class="glass-defs" width="0" height="0" aria-hidden="true">
          <filter id={id} filterUnits="userSpaceOnUse" color-interpolation-filters="sRGB" x="0" y="0" width={map.w} height={map.h}>
            <feImage href={map.href} x="0" y="0" width={map.w} height={map.h} result="map" />
            <feDisplacementMap in="SourceGraphic" in2="map" scale={REFRACT_PX * 2} xChannelSelector="R" yChannelSelector="G" />
          </filter>
        </svg>
      ) : null}
      <span class="glass-rim" aria-hidden="true" ref={rim} />
      <span class="glass-shine" aria-hidden="true" />
    </>
  );
}
