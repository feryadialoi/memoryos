# Memory sky

The web page of MemoryOS, for `memoryos ui` and for a server with accounts, redesigned with DesignOS.
Approved by 兴来大人 on 2026-12-28 from a working mockup ("okay multiple mode build all"), after two
earlier looks were refused as too close to the old page, with a graph that was ugly, not dynamic and
not flexible.

Every fact is a point of light. The points fill the page and take three forms. Everything else opens
in windows over them that a person can move, resize and compare.

## Requirements

- R-001: The page draws each fact of the open space as one point, at most the newest 5,000, and says
  so when there are more. A point is larger the newer its fact is, and its color goes from sky blue for
  an old fact over blue and violet to pink for the newest; a replaced or ended fact is gray. Dark and
  light are one design with the same colors, on black and on white.
  - AC-001: Given a space with 40 facts, when the page opens, then 40 points are drawn.
- R-002: The same points take three forms: by thing (a cluster per person or thing, its
  facts scattered loosely over its name, the newest in the middle), by time (left to right, oldest to newest) and by link (a ring of things with lines across it). Changing the form moves
  the points; it never reloads the page.
  - AC-002: Given any form, when another one is chosen, then the points move there and open windows,
    their text and their scroll position stay.
- R-003: "Play history" and its slider show the memory as it was on any day since the first fact.
- R-004: In the form by thing, a cluster can be dragged. It stays there after a reload, in this browser
  and for this space, until "Reset view".
  - AC-004: Given a dragged cluster, when the page reloads, then the cluster is where it was left.
- R-005: Clicking a cluster opens its facts, a line the facts that link its two ends, and a point its
  fact with history and source. Every thing on the map can also be reached and opened by keyboard.
- R-006: A window can be moved and resized, up to six are open at once, and Esc closes the top one. On
  a narrow screen a window is a sheet at the bottom.
- R-007: What the page could do before stays: all facts with a filter, knowledge pages with versions,
  insights, review with its diff, agent notes, spaces, teams, account, sign-in and invites.
- R-008: A question in the box gives the facts an agent would get, gathers their points in the middle
  and lists them in rank order. Typing part of a name offers the things with that name.
- R-009: A change in the memory updates the page in place. A new fact flies in; windows that did not
  change are not drawn again, so selected text and scroll positions stay.
  - AC-009: Given text selected in an open window, when a new fact arrives, then the text is still
    selected.
- R-010: The page is still when the person asks the system for less motion or turns motion off, and
  stops drawing after a minute without use.
- R-011: Facts, pages, names and insights are untrusted. They reach the page as text only, scripts come
  only from the page's own server, and no file is loaded from outside.
  - AC-011: Given the files of the page, when they are read, then none holds `innerHTML` or an
    `https://` address, except the install command on the account page.

## Not included

The old map's sliders for each layout force and its small map in the detail panel. A cluster is placed
by hand instead, and opening a thing lights up what it is linked to.

## How it is checked

R-011 has tests in the repository. The rest is behavior in a browser, which the repository has no
tests for. It was checked on 2026-12-28 with scripts that drive Chromium against a real memory of 1,213
facts and against made-up data, in dark, light and phone size.
