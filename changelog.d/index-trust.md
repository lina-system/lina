### Fixed

- A node compares the files of a task's checkout with the commit when it looks for unsaved work, and no longer relies on what the checkout's own git index records about them
- A node keeps a folder that the checkout's commit holds, also when the checkout's index does not list it
