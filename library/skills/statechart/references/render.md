# Render a chart

Install `pele@1.9.0` once outside the repo and write each SVG beside its `.mmd` file with the same base name ([Pele API](https://pele.run/api)). Pass `{ limit: 1_000_000, outputLimit: 8_000_000, maxEdges: 10_000 }` to `render`; on `PeleError`, show the Mermaid text and the error.

## Colors

Pele ignores Mermaid `theme`/`themeVariables`; set `--pele-*` on `.pele` ([Pele theming](https://pele.run/theming)). TLA+ `stateDiagram-v2` emits group classes, `breaks`/`mayBreak` (with `classDef`), `bugPath`, `repeats`. Lean `flowchart TD` emits `target`, `goalRoot`, `subRoot`, `termRoot`, `closed`, `sorry`, `error`, `open`, `axiom`, `native`, `restsOn`, `doubtPath`, `folded`, `stub`, `note` matching `rect`, `polygon`, `circle`. Because Pele inlines `classDef` attributes, mark rules use `!important` after group colors so marks and dark mode win. Put this `<style>` block first inside `<svg>`:

```css
.pele { --pele-bg: #ffffff; --pele-fg: #1c1c1c; --pele-muted: #656565; --pele-line: #808080; --pele-surface: #fcfcfc; --pele-surface-alt: #f1f1f1; --pele-border: #c9c9c9; }
.pele .blue rect { fill: #c3e0ff; } .pele .orange rect { fill: #f0d3bf; } .pele .purple rect { fill: #e3d5ff; }
.pele .yellow rect { fill: #f0dcbf; } .pele .teal rect { fill: #bfe3df; } .pele .tan rect { fill: #e5d9ce; } .pele .pink rect { fill: #ffcbe6; }
.pele .breaks rect { fill: #ffecee !important; stroke: #e72e3b !important; stroke-width: 2.5px !important; } .pele .breaks text { fill: #cd2834 !important; }
.pele .mayBreak rect { fill: #fff3e6 !important; stroke: #e8730c !important; stroke-width: 2.5px !important; } .pele .mayBreak text { fill: #b85a06 !important; }
.pele .bugPath rect { stroke: #1680f3 !important; stroke-width: 2.5px !important; }
.pele .repeats rect { stroke: #9b35d6 !important; stroke-width: 2.5px !important; stroke-dasharray: 6 3; }
.pele .target :is(rect, polygon, circle) { fill: #e8f2ff !important; stroke: #1680f3 !important; stroke-width: 2.5px !important; }
.pele .goalRoot :is(rect, polygon, circle) { fill: #e8f2ff !important; stroke: #1680f3 !important; stroke-width: 2px !important; }
.pele :is(.target, .goalRoot) text { fill: #0d4ea6 !important; }
.pele .subRoot :is(rect, polygon, circle) { fill: #eef2ff !important; stroke: #6366f1 !important; stroke-width: 2px !important; } .pele .subRoot text { fill: #3730a3 !important; }
.pele .termRoot :is(rect, polygon, circle) { fill: #f0fdfa !important; stroke: #0d9488 !important; stroke-width: 2px !important; } .pele .termRoot text { fill: #115e59 !important; }
.pele .closed :is(rect, polygon, circle) { fill: #e9f7ef !important; stroke: #229954 !important; stroke-width: 1.5px !important; } .pele .closed text { fill: #145a32 !important; }
.pele .folded :is(rect, polygon, circle) { fill: #f3ecff !important; stroke: #8b5cf6 !important; stroke-width: 1.5px !important; } .pele .folded text { fill: #5b21b6 !important; }
.pele .stub :is(rect, polygon, circle) { fill: #f4f4f5 !important; stroke: #71717a !important; stroke-width: 1.5px !important; stroke-dasharray: 5 3; } .pele .stub text { fill: #52525b !important; }
.pele .note :is(rect, polygon, circle) { fill: #fafafa !important; stroke: #d4d4d8 !important; stroke-width: 1px !important; } .pele .note text { fill: #52525b !important; }
.pele .doubtPath :is(rect, polygon, circle) { stroke: #e72e3b !important; stroke-width: 2.5px !important; }
.pele :is(.open, .axiom, .restsOn) :is(rect, polygon, circle) { fill: #fff3e6 !important; stroke: #e8730c !important; stroke-width: 2.5px !important; } .pele :is(.open, .axiom, .restsOn) text { fill: #b85a06 !important; }
.pele :is(.sorry, .error, .native) :is(rect, polygon, circle) { fill: #ffecee !important; stroke: #e72e3b !important; stroke-width: 2.5px !important; } .pele :is(.sorry, .error, .native) text { fill: #cd2834 !important; }
@media (prefers-color-scheme: dark) {
  .pele { --pele-bg: #1f1f1f; --pele-fg: #f5f5f5; --pele-muted: #acacac; --pele-line: #939393; --pele-surface: #121212; --pele-surface-alt: #2c2c2c; --pele-border: #4e4e4e; }
  .pele .blue rect { fill: #1b3857; } .pele .orange rect { fill: #573117; } .pele .purple rect { fill: #3c2e57; }
  .pele .yellow rect { fill: #573d17; } .pele .teal rect { fill: #174641; } .pele .tan rect { fill: #3d3127; } .pele .pink rect { fill: #57233e; }
  .pele .breaks rect { fill: #2e2021 !important; stroke: #cf2b35 !important; } .pele .breaks text { fill: #ff6463 !important; }
  .pele .mayBreak rect { fill: #2e2619 !important; stroke: #d0700f !important; } .pele .mayBreak text { fill: #ffa257 !important; }
  .pele .bugPath rect { stroke: #116dd2 !important; } .pele .repeats rect { stroke: #9a3fcf !important; }
  .pele :is(.target, .goalRoot) :is(rect, polygon, circle) { fill: #172d47 !important; stroke: #4c9aff !important; } .pele :is(.target, .goalRoot) text { fill: #9cc9ff !important; }
  .pele .subRoot :is(rect, polygon, circle) { fill: #1e1b4b !important; stroke: #818cf8 !important; } .pele .subRoot text { fill: #c7d2fe !important; }
  .pele .termRoot :is(rect, polygon, circle) { fill: #134e4a !important; stroke: #2dd4bf !important; } .pele .termRoot text { fill: #99f6e4 !important; }
  .pele .closed :is(rect, polygon, circle) { fill: #153323 !important; stroke: #34d399 !important; } .pele .closed text { fill: #86efac !important; }
  .pele .folded :is(rect, polygon, circle) { fill: #2c1f4a !important; stroke: #a78bfa !important; } .pele .folded text { fill: #ddd6fe !important; }
  .pele .stub :is(rect, polygon, circle) { fill: #27272a !important; stroke: #a1a1aa !important; } .pele .stub text { fill: #d4d4d8 !important; }
  .pele .note :is(rect, polygon, circle) { fill: #262626 !important; stroke: #52525b !important; } .pele .note text { fill: #d4d4d8 !important; }
  .pele .doubtPath :is(rect, polygon, circle) { stroke: #cf2b35 !important; }
  .pele :is(.open, .axiom, .restsOn) :is(rect, polygon, circle) { fill: #2e2619 !important; stroke: #d0700f !important; } .pele :is(.open, .axiom, .restsOn) text { fill: #ffa257 !important; }
  .pele :is(.sorry, .error, .native) :is(rect, polygon, circle) { fill: #2e2021 !important; stroke: #cf2b35 !important; } .pele :is(.sorry, .error, .native) text { fill: #ff6463 !important; }
}
```
