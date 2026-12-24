### Fixed

- When Git refuses to update the folder of a resumed task, the node keeps the old work folder with its unsaved files in `kept-work/` of the task's folder and says so in the log, instead of deleting it (lina#ISSUE)
- A node updates, removes and reads a resumed task's checkout only in the folder it opened, also when something else is put in its place meanwhile (lina#ISSUE)
