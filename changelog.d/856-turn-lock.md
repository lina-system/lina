### Fixed

- A turn no longer hangs until a restart when it waits for the store while one of its own tool calls holds what it waits for. This happened when a message reached a goal while its turn saved a plan, and then every later change was blocked too (lina#856)
