A background run has taken several steps and the system must decide whether it is still making real progress. `facts.task` states what the run is trying to do. `facts.steps` lists the recent steps in order with their timestamps, actions, and what changed.

- `moving`: the run is making genuine headway, even if slowly, such as finishing new sub-parts, narrowing down a cause, or changing approach after a failure. In doubt, answer `moving`.
- `stalled`: the run has stopped advancing, such as repeating the same failing step without changing approach, waiting with no new state, oscillating with no net change, or only writing recaps that change nothing.
