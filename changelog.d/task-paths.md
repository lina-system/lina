### Fixed

- The node no longer deletes unsaved work when it cannot go on in a task's checkout: because Git refuses the update, or because a run was stopped during a rebase or on a branch of its own. It keeps the old work folder in `kept-work/` of the task's folder and says so in the log (lina#ISSUE)
- An update of a task's checkout no longer writes over an ignored file (lina#ISSUE)
- When a task goes on in its checkout, the node updates, removes and pushes only the folder it opened, also when something else is put in its place meanwhile. On macOS a moment remains at the steps that name the folder by its path (lina#ISSUE)
