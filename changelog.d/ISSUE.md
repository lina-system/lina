### Fixed

- When a node cannot list its containers, volumes, networks or images, its cleanup sweep no longer removes a container, volume or network that a newer, still running attempt recorded under the same name (lina#ISSUE)
