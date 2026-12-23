### Fixed

- A turn no longer hangs until a restart when it waits for the store while one of its own tool calls, or the shortening of its long conversation, holds what it waits for. This happened when a message reached a goal while its turn saved a plan, and then every later change was blocked too
- A tool answer that comes in after the turn started a new engine can no longer be taken for the answer of another call. Answers that were held back while the conversation was being shortened are not covered
- Stopping a turn that has paused for its open tool calls no longer breaks the end of the turn
