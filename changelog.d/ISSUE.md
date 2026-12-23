### Fixed

- When a node cannot list its containers, volumes, networks or images, its cleanup sweep no longer removes one that a newer, still running attempt recorded under the same name (lina#ISSUE)
