### Fixed

- The node no longer deletes unsaved work when it cannot go on in a task's checkout: because Git refuses the update, or because a run was stopped during a rebase or on another branch. It keeps the old work folder in `kept-work/` of the task's folder and says so in the log (lina#ISSUE)
- An update of a task's checkout no longer writes over an ignored file, and no run starts in a new clone in which a Git filter failed (lina#ISSUE)
- While a run works and when it is saved, the node takes `PROGRESS.md` and the checkpoint's files only from the task folder it opened, also when something else is put in its place (lina#ISSUE)
- The update of a task's checkout and the push write only into the folder the node opened, also when something else is put in its place meanwhile. On macOS a moment remains at the steps that need the folder's path (lina#ISSUE)
