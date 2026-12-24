### Fixed

- A node follows no link when it opens the log, the brief and the scanned copy of an artifact of a task. A task can no longer make the node write one of them into another file (lina#ISSUE)
- What a task leaves in place of its log no longer stops the node's disk check, and a running task keeps its folder when its log is replaced (lina#ISSUE)
- A secrets folder an older node left that cannot be removed no longer keeps the node from starting. The node names the task in its output, clears the other tasks, and follows no link in the place of a task's folder (lina#ISSUE)
