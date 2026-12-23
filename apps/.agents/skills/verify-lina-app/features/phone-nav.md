# Navigation

Home shows the agent groups and goals. The full app has four fixed destinations and a separate search button. The work-only build starts at the to-do list.

## Platforms

- `web`: shipped.

## Intended behavior

Below 600 px the floating bar stays put while scrolling. It hides in conversations and goal threads, where search moves to the header. From 600 px the rail stays visible. At 900 px a goal column joins the body. At 1280 px a chat detail can stand beside the conversation.

## Sub-features

Home filters and Feed views replace the current address. Each tab has its own six-level path. In-screen links push, selecting a sibling replaces, and revisiting a screen rewinds. Re-tapping a tab shows its first screen. Back from another tab’s first screen goes Home. Reload restores the path in this session.

## How to get to it (user POV)

Open Home and choose `내 할 일` below the face row. Its count disappears at zero. On a phone it matches the badge on Home; the desktop rail has no badge. On desktop the selected row stays beside the tasks. On a phone the tasks fill the screen. Go back to Home, open a conversation from an agent name and use search. Back returns first to the conversation and then to Home.

## Driving it with verify.mjs

Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive phone-nav`. At both widths check the destinations, the to-do count (with the Home badge on a phone only), quick add, focused search, native Back, tab switching and re-tap. The browser geometry and scroll assertions are in `tests/m4-navigation-journey.spec.ts`, `tests/layout-design.spec.ts` and `tests/chat-layout.spec.ts`.

## Gotchas

- On an iOS Home Screen web app, swipe once from the edge. Check that Back returns exactly one level and that the previous scroll position is restored.
- In an installed Android PWA, try system Back and predictive Back. Cancel once, then commit. Check that no level is skipped and that Back on Home exits the app.

## Not goals

No horizontal swipe between tabs and no JavaScript edge drag.
