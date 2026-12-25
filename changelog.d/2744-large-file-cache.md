### Fixed

- A node uses a large file from its cache only after checking that the content is the expected one. Any other file is downloaded again, also when a run is restored (lina#2744)
