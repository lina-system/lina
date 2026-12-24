### Fixed

- When a run ends, the node takes its result and artifacts only from the run's own work folder. If something else is in that folder's place, it hands on neither and the run's log says so (lina#ISSUE)
