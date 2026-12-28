# 0014: The web page is a sky of facts with windows

Status: accepted, 2026-12-28

## Decision

The web page draws every fact as a point on one canvas and moves the same points between three forms.
Lists, pages, review and settings open in windows over it. It uses the stylesheet of DesignOS, copied
into the repository, and stays plain HTML, CSS and JavaScript with no build step.

## Why

- A map of entities hid the memory itself: a thing with 200 facts was one circle. A point per fact
  shows how much is known, how new it is, and what was replaced, without a separate chart.
- Tabs made a person leave one page to see another. Windows let them compare, for example an edit with
  the page it changes.
- One canvas with 1,200 moving points holds 75 frames a second. The same number of page elements would
  not.
- Clusters are placed by a short calculation in `sky.js`, so d3-force is no longer needed.

## Costs

- The page reads up to 5,000 facts, 500 per request. A space with more shows the newest ones.
- A canvas is one picture to a screen reader, so hidden buttons name each thing and open it.
- Changes to `ds.css` belong in DesignOS and are copied here again.
