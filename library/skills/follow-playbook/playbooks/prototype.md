### Prototype
**You own the design decision, not the code.** Throwaway instrument; real build follows **Feature**. Speed over polish, no tests/abstractions.
1. Scope the decision to settle (layout, interaction, density, timing); if none, route to **Feature**. Gather references if design space is open.
2. Build throwaway in an isolated scratch dir (vanilla HTML/CSS/JS or lightest stack; or smallest script for behavioral forks). Put competing variants behind one labeled switcher (**exhaust-the-design-space**).
3. Observe on the real UI/surface (screenshots for visual, logged output/timing for behavioral) and hand chosen direction to **Feature** / `architect`.
**Reply:** variants explored, evidence (screenshots/timings), tradeoffs, recommendation, scratch path (state it is throwaway).
