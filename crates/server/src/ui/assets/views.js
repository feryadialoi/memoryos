"use strict";

// What the windows show. Every function here returns nodes made with h(), from the data its window
// loaded, and opens other windows for detail.

const TONES = { current: "ds-ok", waiting: "ds-warn", bad: "ds-bad", past: "" };
const badge = (label, kind) => h("span", { class: `ds-badge ${TONES[kind] ?? ""}` }, label);
const loading = () => h("div", { class: "loading", role: "status" }, "Loading");
const plural = (count, word) => `${count.toLocaleString()} ${word}${count === 1 ? "" : "s"}`;

function empty(title, text, ...more) {
  return h("div", { class: "ds-empty" }, h("h3", { class: "ds-empty-title" }, title), h("p", { class: "ds-empty-text" }, text), more);
}

// One choice out of a few, as a row of words.
function choices(label, options, value, pick) {
  return h("div", { class: "ds-tabs", role: "radiogroup", "aria-label": label }, options.map(([key, text]) => h("button", {
    class: "ds-tab", role: "radio", "aria-checked": key === value ? "true" : "false", onclick: () => pick(key),
  }, text)));
}

function searchField(id, label, value, oninput) {
  return h("input", { class: "ds-input filter", id, type: "search", placeholder: label, "aria-label": label, value, oninput: (event) => oninput(event.target.value) });
}

// ---- Facts ------------------------------------------------------------------------------------

const FACTS_AT_ONCE = 150;

function factRow(fact, rank) {
  const status = factStatus(fact);
  return h("button", {
    class: `row${status.key === "current" ? "" : " is-past"}`, onclick: () => openFact(fact.id),
    onmouseenter: () => sky.pick(fact.id), onmouseleave: () => sky.pick(null),
  },
    h("div", { class: "row-text" }, rank && h("span", { class: "rank" }, rank), fact.statement),
    h("div", { class: "meta" },
      status.key !== "current" && badge(status.label, status.kind),
      h("span", {}, humanize(fact.predicate)),
      h("span", {}, status.key === "current" ? `since ${date(fact.valid_from)}` : `${date(fact.valid_from)} to ${date(fact.valid_to || fact.invalidated_at) || "now"}`),
      h("span", {}, TRUST[fact.trust][0])));
}

const matches = (needle) => (fact) => !needle || fact.statement.toLowerCase().includes(needle)
  || (fact.subject_name || "").toLowerCase().includes(needle) || humanize(fact.predicate).toLowerCase().includes(needle);

// Facts with "Now, Past, All", a filter, and more on request. `grouped` puts them under their things.
function factList(win, facts, grouped) {
  const { ui } = win;
  ui.state ??= "current";
  ui.filter ??= "";
  ui.shown ??= FACTS_AT_ONCE;
  const results = h("div", {});
  const fill = () => {
    const inState = facts.filter((fact) => ui.state === "all" || (factStatus(fact).key === "current") === (ui.state === "current"));
    const list = inState.filter(matches(ui.filter.trim().toLowerCase()));
    results.replaceChildren();
    if (!list.length) {
      const words = { current: "Nothing is known now", past: "Nothing has been replaced yet", all: "No facts yet" };
      append(results, [ui.filter ? empty("No match", "Nothing in this list matches. Ask in the box below to search by meaning.") : empty(words[ui.state], "Facts your agent saves show up here.")]);
      return;
    }
    const seen = list.slice(0, ui.shown);
    const groups = new Map();
    for (const fact of seen) {
      if (!groups.has(fact.subject_id)) groups.set(fact.subject_id, []);
      groups.get(fact.subject_id).push(fact);
    }
    append(results, [
      grouped ? [...groups.values()].map((items) => h("section", { class: "group" },
        h("button", { class: "group-title", onclick: () => openThing(items[0].subject_id) }, items[0].subject_name, h("span", { class: "kind-tag" }, humanize(items[0].subject_kind))),
        items.map((fact) => factRow(fact)))) : seen.map((fact) => factRow(fact)),
      list.length > seen.length && h("button", { class: "ds-btn more", onclick: () => { ui.shown += FACTS_AT_ONCE; fill(); } }, `Show more, ${(list.length - seen.length).toLocaleString()} left`),
    ]);
  };
  fill();
  return h("div", {},
    h("div", { class: "toolbar" },
      choices("Which facts", [["current", "Known now"], ["past", "Replaced"], ["all", "All"]], ui.state, (state) => { ui.state = state; ui.shown = FACTS_AT_ONCE; drawWindow(win); }),
      facts.length > 8 && searchField(`filter-${win.key}`, "Filter this list", ui.filter, (text) => { ui.filter = text; ui.shown = FACTS_AT_ONCE; fill(); })),
    results);
}

function openFacts(state) {
  const win = openWindow({
    key: "facts", title: "All facts", width: 520, height: 640, ui: { state },
    load: async () => S.facts,
    view: (self) => {
      const now = self.data.filter((fact) => factStatus(fact).key === "current").length;
      nameWindow(self, "All facts", `${now.toLocaleString()} known now, ${(S.facts.length - now).toLocaleString()} replaced or ended${S.factsLeft ? `. These are the newest ${S.facts.length.toLocaleString()}` : ""}`);
      return factList(self, self.data, true);
    },
  });
  if (state && win.ui.state !== state) { win.ui.state = state; drawWindow(win); }
}

// A person or thing: what is known about it, and what it is linked to.
function openThing(id) {
  const thing = sky.thing(id);
  if (!thing) return;
  sky.setFocus(id);
  openWindow({
    key: `thing:${id}`, title: thing.name, note: humanize(thing.kind), height: 520,
    load: async () => (await api(`facts?${scopeQuery({ state: "all", limit: THING_FACTS, entity: id })}`)).facts,
    onClose: () => { if (sky.look().focus === id) sky.setFocus(null); },
    view: (win) => {
      const now = win.data.filter((fact) => factStatus(fact).key === "current").length;
      const about = sky.thing(id) || thing;
      const linked = [...about.links.entries()].sort((a, b) => b[1].weight - a[1].weight);
      const all = win.ui.allLinks;
      nameWindow(win, about.name, `${sentence(humanize(about.kind))}, ${plural(now, "fact")} known now${win.data.length >= THING_FACTS ? `, the newest ${THING_FACTS} are listed` : ""}`);
      return h("div", {},
        linked.length > 0 && h("div", { class: "links", "aria-label": "Linked to" },
          linked.slice(0, all ? undefined : 8).map(([key, link]) => h("button", { class: "ds-pill", title: `${factCount(link.weight)} connect them`, onclick: () => openThing(key) }, (link.a.id === key ? link.a : link.b).name)),
          linked.length > 8 && !all && h("button", { class: "ds-link link-btn", onclick: () => { win.ui.allLinks = true; drawWindow(win); } }, `${linked.length - 8} more`)),
        factList(win, win.data, false));
    },
  });
}

// The facts behind a line. The ones that state the link come before the ones that only name the other.
function openLink(link) {
  const { a, b } = link;
  openWindow({
    key: `link:${a.id} ${b.id}`, title: `${a.name} and ${b.name}`,
    load: async () => (await api(`facts?${scopeQuery({ state: "current", limit: THING_FACTS, entity: a.id, other: b.id })}`)).facts,
    view: (win) => {
      const states = (fact) => fact.object_id === a.id || fact.object_id === b.id;
      const list = (title, items) => items.length > 0 && h("section", { class: "section" }, h("h3", {}, title), items.map((fact) => factRow(fact)));
      nameWindow(win, `${a.name} and ${b.name}`, `${plural(win.data.length, "fact")} connect them now`);
      return h("div", {},
        h("div", { class: "links" }, [a, b].map((thing) => h("button", { class: "ds-pill", onclick: () => openThing(thing.id) }, thing.name))),
        list("Facts that state the link", win.data.filter(states)), list("Facts that mention both", win.data.filter((fact) => !states(fact))));
    },
  });
}

function openFact(id) {
  openWindow({
    key: `fact:${id}`, title: "Fact",
    load: async () => {
      const [fact, history] = await Promise.all([api(`facts/${id}`), api(`facts/${id}/history`)]);
      const sources = await Promise.all(fact.source_episode_ids.slice(0, 3).map((episode) => api(`episodes/${episode}`).catch(() => null)));
      return { fact, history: [...history.facts].sort((a, b) => new Date(a.valid_from) - new Date(b.valid_from)), sources: sources.filter(Boolean) };
    },
    view: (win) => {
      const about = S.facts.find((fact) => fact.id === id);
      nameWindow(win, about ? about.subject_name : "Fact", sentence(humanize(win.data.fact.predicate)));
      return renderFact(win.data, about);
    },
  });
}

function renderFact({ fact, history, sources }, about) {
  const trust = TRUST[fact.trust];
  const status = factStatus(fact);
  return h("div", {},
    h("p", { class: "statement" }, fact.statement),
    h("div", { class: "meta" }, badge(status.label, status.kind),
      about && h("button", { class: "ds-link link-btn", onclick: () => openThing(about.subject_id) }, `Everything about ${about.subject_name}`)),
    history.length > 1 && h("section", { class: "section" }, h("h3", {}, "How this changed"),
      h("div", { class: "chain" }, history.map((item) => h("button", {
        class: `chain-item${factStatus(item).key === "current" ? " now" : ""}${item.id === fact.id ? " here" : ""}`,
        "aria-current": item.id === fact.id ? "true" : null, onclick: () => openFact(item.id),
      },
        h("div", {}, item.statement),
        h("div", { class: "meta" }, `${date(item.valid_from)} to ${item.valid_to ? date(item.valid_to) : "now"}`))))),
    h("dl", { class: "fields" },
      h("dt", {}, "True from"), h("dd", {}, date(fact.valid_from)),
      h("dt", {}, "True until"), h("dd", {}, fact.valid_to ? date(fact.valid_to) : status.key === "current" ? "Still true" : "Not set"),
      fact.expires_at && [h("dt", {}, "Expires"), h("dd", {}, date(fact.expires_at))],
      h("dt", {}, "Learned"), h("dd", {}, `${date(fact.recorded_at)} (${ago(fact.recorded_at)})`),
      fact.invalidated_at && [h("dt", {}, "Retracted"), h("dd", {}, date(fact.invalidated_at))],
      h("dt", {}, "Trust"), h("dd", {}, trust[0], h("div", { class: "help" }, trust[1])),
      h("dt", {}, "Space"), h("dd", {}, fact.scope)),
    sources.length > 0 && h("section", { class: "section" }, h("h3", {}, "Where it came from"),
      sources.map((episode) => h("div", { class: "quote" },
        h("span", { class: "quote-label" }, `${episode.source}, ${date(episode.occurred_at)}`), episode.content))),
    fact.status === "quarantined" && decideButtons((action) => decide(fact.id, action)));
}

// Approve and Reject. Both wait for the answer, so nothing is sent twice.
function decideButtons(send, ...more) {
  const press = (action) => (event) => {
    const buttons = [...event.target.parentElement.querySelectorAll(".ds-btn")];
    for (const button of buttons) button.disabled = true;
    send(action).finally(() => { for (const button of buttons) button.disabled = false; });
  };
  return h("div", { class: "actions" },
    h("button", { class: "ds-btn ds-btn-primary", onclick: press("approve") }, "Approve"),
    h("button", { class: "ds-btn ds-btn-danger", onclick: press("reject") }, "Reject"), more);
}

// What the agent would get for a question. The points gather in the same order.
function openAnswers(query) {
  closeWindow(openWindows.get("ask"));
  openWindow({
    key: "ask", title: "Best matches", note: `For “${query}”`, width: 420, height: 560, keepFocus: true,
    load: async (win) => {
      win.answer ??= (await api("recall", { method: "POST", body: { scopes: [S.scope], query, limit: 10 } })).facts;
      if (openWindows.get("ask") === win) sky.setHits(win.answer.map(({ fact }) => fact.id));
      return win.answer;
    },
    onClose: () => { sky.setHits(null); const box = document.getElementById("ask"); if (box?.value.trim() === query) box.value = ""; },
    view: (win) => (win.data.length
      ? h("div", {}, h("p", { class: "help" }, "This is what your agent would get, best first."), win.data.map(({ fact }, index) => factRow(fact, index + 1)))
      : empty("Nothing found", "No fact that is true now matches this question.")),
  });
}

// ---- Insights ---------------------------------------------------------------------------------

// Highest level first: what to do, what it means, who or what this is.
const LEVEL = {
  guidance: ["Guidance", "What to do about it"],
  understanding: ["Understanding", "What it means"],
  context: ["Context", "Who or what this is"],
};

const INSIGHT_STATUS = {
  active: ["Current", "current", "Your agent is shown this."],
  stale: ["Out of date", "waiting", "Something it was built on changed. Your agent is not shown it until it looks again."],
  quarantined: ["Waiting for review", "waiting", "Held back until you approve it in Review."],
  rejected: ["Rejected", "bad", "You rejected it. Your agent is never shown it."],
  retired: ["Retired", "past", "Withdrawn as no longer true."],
  superseded: ["Replaced", "past", "A newer insight took its place."],
};

const insightStatus = (status) => INSIGHT_STATUS[status] || [humanize(status), "past", ""];

// What happened to one source of a stale insight.
const CHANGE = {
  superseded: "Replaced by a newer fact",
  invalidated: "Retracted",
  expired: "Expired",
  purged: "Removed or lowered in trust by a purge",
  insight_changed: "The insight it builds on changed",
};

function changeText(change) {
  if (change.change === "insight_changed" && change.status) {
    return `The insight it builds on is now ${insightStatus(change.status)[0].toLowerCase()}`;
  }
  return CHANGE[change.change] || humanize(change.change);
}


function openInsights() {
  openWindow({
    key: "insights", title: "Insights", width: 520, height: 640, ui: { state: "active", level: null },
    load: async ({ ui: { state } }) => {
      const params = { scopes: S.scope, limit: INSIGHT_LIMIT };
      if (state !== "all") params.status = state;
      return (await api(`insights?${new URLSearchParams(params)}`)).insights;
    },
    view: (win) => {
      const { ui, data } = win;
      nameWindow(win, "Insights", data.length >= INSIGHT_LIMIT ? `The newest ${INSIGHT_LIMIT}` : "What several facts mean together");
      const bar = h("div", { class: "toolbar" }, choices("Which insights", [["active", "Current"], ["stale", "Out of date"], ["all", "All"]], ui.state,
        (state) => { ui.state = state; win.data = win.seen = null; drawWindow(win); loadWindow(win); }));
      if (!data.length) {
        return h("div", {}, bar, ui.state === "stale" ? empty("Nothing is out of date", "An insight goes out of date when a fact it was built on changes. None has.")
          : empty("No insights yet", "When your agent works out what several facts mean together, it saves an insight. They show up here."));
      }
      return h("div", {}, bar, Object.entries(LEVEL).map(([level, [label, help]]) => {
        const items = data.filter((insight) => insight.level === level);
        return items.length > 0 && h("section", { class: "group" },
          h("h3", { class: "group-title" }, label, h("span", { class: "kind-tag" }, `${help}, ${items.length}`)), items.map(insightRow));
      }));
    },
  });
}

function changeSummary(reasons) {
  const counts = new Map();
  for (const reason of reasons || []) counts.set(reason.change, (counts.get(reason.change) || 0) + 1);
  const words = { superseded: "replaced", invalidated: "retracted", expired: "expired", purged: "purged", insight_changed: "changed" };
  return [...counts].map(([change, n]) => `${n} source${n === 1 ? "" : "s"} ${words[change] || humanize(change)}`).join(", ");
}

function insightRow(insight) {
  const [label, kind] = insightStatus(insight.status);
  const ended = ["rejected", "retired", "superseded"].includes(insight.status);
  return h("button", {
    class: `row${ended ? " is-past" : ""}`,
    onclick: () => openInsight(insight.id),
  },
    h("div", { class: "row-text" }, insight.statement),
    h("div", { class: "meta" },
      insight.status !== "active" && badge(label, kind),
      insight.status === "stale" && h("span", { class: "change" }, changeSummary(insight.stale_reason)),
      h("span", {}, `${insight.sources.length} source${insight.sources.length === 1 ? "" : "s"}`),
      h("span", {}, `since ${date(insight.valid_from)}`),
      h("span", {}, TRUST[insight.trust]?.[0] || insight.trust)));
}

function openInsight(id) {
  openWindow({
    key: `insight:${id}`, title: "Insight", height: 520,
    load: () => api(`insights/${id}`),
    view: (win) => {
      const level = LEVEL[win.data.level] || [humanize(win.data.level), ""];
      nameWindow(win, "Insight", `${level[0]}: ${level[1].toLowerCase()}`);
      return renderInsight(win.data);
    },
  });
}

const openSource = (kind, id) => (kind === "insight" ? openInsight(id) : openFact(id));

function renderInsight(insight) {
  const [label, kind, meaning] = insightStatus(insight.status);
  const level = LEVEL[insight.level] || [humanize(insight.level), ""];
  const trust = TRUST[insight.trust] || [insight.trust, ""];
  const changes = new Map((insight.stale_reason || []).map((change) => [change.id, change]));
  const views = insight.source_views || [];
  const byId = new Map(views.map((view) => [view.id, view]));
  const history = insight.history || [];
  return h("div", {},
    h("p", { class: "statement" }, insight.statement),
    h("div", { class: "meta" }, badge(label, kind)),
    h("dl", { class: "fields" },
      h("dt", {}, "Level"), h("dd", {}, level[0], h("div", { class: "help" }, level[1])),
      h("dt", {}, "Status"), h("dd", {}, label, meaning && h("div", { class: "help" }, meaning)),
      h("dt", {}, "True from"), h("dd", {}, date(insight.valid_from)),
      insight.valid_to && [h("dt", {}, "Until"), h("dd", {}, date(insight.valid_to))],
      h("dt", {}, "Learned"), h("dd", {}, `${date(insight.recorded_at)} (${ago(insight.recorded_at)})`),
      h("dt", {}, "Written by"), h("dd", {}, writtenBy(insight.written_by)),
      h("dt", {}, "Trust"), h("dd", {}, trust[0], trust[1] && h("div", { class: "help" }, trust[1])),
      h("dt", {}, "Space"), h("dd", {}, insight.scope)),
    insight.superseded_by && h("div", { class: "section" },
      h("button", { class: "ds-link link-btn", onclick: () => openInsight(insight.superseded_by) }, "Read the insight that replaced it")),
    insight.pending_supersede_of && h("div", { class: "section" },
      h("button", { class: "ds-link link-btn", onclick: () => openInsight(insight.pending_supersede_of) }, "Read the insight it would replace")),
    changes.size > 0 && h("div", { class: "section" }, h("h3", {}, "What changed"),
      [...changes.values()].map((change) => h("div", { class: "change-item" },
        h("div", { class: "change" }, changeText(change)),
        h("div", { class: "row-text" }, byId.get(change.id)?.statement ?? "Deleted by a purge"),
        change.by && h("button", { class: "ds-link link-btn", onclick: () => openFact(change.by) }, "Read the newer fact")))),
    h("div", { class: "section" }, h("h3", {}, `Built on ${views.length} source${views.length === 1 ? "" : "s"}`),
      views.map(renderSourceView)),
    history.length > 0 && h("div", { class: "section" }, h("h3", {}, "Insights it replaced"),
      h("div", { class: "chain" }, history.map((item) => h("button", { class: "chain-item", onclick: () => openInsight(item.id) },
        h("div", { class: "row-text" }, item.statement),
        h("div", { class: "meta" }, `${date(item.valid_from)} to ${item.valid_to ? date(item.valid_to) : "now"}`))))),
    insight.status === "quarantined" && decideButtons((action) => decideInsight(insight.id, action)),
    (insight.status === "active" || insight.status === "stale") && h("div", { class: "actions" },
      reviewsHere(insight.scope) && h("button", { class: "ds-btn ds-btn-danger", onclick: () => retireInsight(insight) }, "Retire")));
}

// One source as it is now: a fact or a lower insight, which opens in its own window. What changed is
// shown once, above, under "What changed".
function renderSourceView(view) {
  const content = [
    h("div", { class: "source-top" },
      h("span", { class: "kind-tag" }, view.kind === "insight" ? "Insight" : "Fact"),
      badge(view.current ? "Current" : "No longer current", view.current ? "current" : "past")),
    h("div", { class: "row-text" }, view.statement ?? "Deleted by a purge"),
  ];
  // A purged source has nothing left to open.
  if (view.statement === null || view.statement === undefined) return h("div", { class: "row" }, content);
  return h("button", { class: "row", onclick: () => openSource(view.kind, view.id) }, content);
}

// ---- Review -----------------------------------------------------------------------------------

function openReview() {
  openWindow({
    key: "review", title: "Review", width: 620, height: 680, load: loadReview,
    view: (win) => {
      const { facts, pages, insights, denied } = win.data;
      const count = facts.length + pages.length + insights.length;
      nameWindow(win, "Review", count ? `${count} waiting for you` : "");
      if (denied) return empty("Review needs the admin key", "This page is using a key that cannot review. Run memoryos setup to create the admin key.");
      if (!count) return empty("All clear", "Nothing is waiting. Facts, page edits and insights held back from your agent's memory show up here for you to decide.");
      const titled = [facts, pages, insights].filter((list) => list.length).length > 1;
      const part = (title, list, draw) => list.length > 0 && h("section", { class: "group" }, titled && h("h3", { class: "group-title" }, title, h("span", { class: "kind-tag" }, list.length)), list.map(draw));
      return h("div", {},
        h("p", { class: "help" }, "Your agent cannot recall these until you approve them. Check the source: outside content can try to plant false facts."),
        part("Page edits", pages, renderPageEdit), part("Insights", insights, renderInsightReview), part("Facts", facts, renderFactReview));
    },
  });
}

const detailsButton = (open) => h("button", { class: "ds-link link-btn at-end", onclick: open }, "Details");

function renderInsightReview({ insight, sources, replaces }) {
  return h("article", { class: "card" },
    h("p", { class: "statement" }, insight.statement),
    h("div", { class: "meta" },
      h("span", {}, LEVEL[insight.level]?.[0] || insight.level),
      h("span", {}, TRUST[insight.trust]?.[0] || insight.trust),
      h("span", {}, `by ${writtenBy(insight.written_by)}`),
      h("span", {}, `added ${ago(insight.recorded_at)}`)),
    replaces && h("div", { class: "quote" }, h("span", { class: "quote-label" }, "Would replace"), replaces.statement),
    h("div", { class: "quote" }, h("span", { class: "quote-label" }, `Built on ${plural(insight.sources.length, "source")}`),
      sources ? h("ul", { class: "source-quotes" }, sources.map((view) => h("li", {}, view.statement ?? "Deleted by a purge")))
        : "The sources could not be read."),
    decideButtons((action) => decideInsight(insight.id, action), detailsButton(() => openInsight(insight.id))));
}

function renderFactReview({ fact, replaces, source }) {
  return h("article", { class: "card" },
    h("p", { class: "statement" }, fact.statement),
    h("div", { class: "meta" }, h("span", {}, humanize(fact.predicate)), h("span", {}, TRUST[fact.trust][0]), h("span", {}, `added ${ago(fact.recorded_at)}`)),
    replaces && h("div", { class: "quote" }, h("span", { class: "quote-label" }, "Would replace"), replaces.statement),
    source && h("div", { class: "quote" }, h("span", { class: "quote-label" }, `Source: ${source.source}`), source.content),
    decideButtons((action) => decide(fact.id, action), detailsButton(() => openFact(fact.id))));
}

function renderPageEdit({ version, current }) {
  const stale = version.base_version !== current;
  const conflict = S.pageConflicts.has(pendingKey(version)) || stale;
  const isNew = version.base_version === null;
  const pruned = !isNew && version.base_body === null;
  let base;
  if (isNew) base = current === null ? "New page" : `New page, but version ${current} now exists`;
  else base = `Edits version ${version.base_version}${stale ? `, current is ${current ?? "none"}` : ""}`;
  return h("article", { class: "card" },
    h("p", { class: "statement" }, version.title),
    h("div", { class: "meta" },
      h("span", { class: "slug" }, version.slug),
      h("span", {}, `version ${version.version}`),
      h("span", {}, base),
      h("span", {}, TRUST[version.trust]?.[0] || version.trust),
      h("span", {}, `by ${writtenBy(version.edited_by)}`),
      h("span", {}, `added ${ago(version.edited_at)}`)),
    version.summary && h("div", { class: "quote" }, h("span", { class: "quote-label" }, "What changed"), version.summary),
    conflict && h("div", { class: "ds-alert ds-bad", role: "alert" }, VERSION_CONFLICT),
    pruned && h("p", { class: "help diff-note" }, `Version ${version.base_version} is no longer kept, so the whole new text is shown.`),
    renderDiff(isNew || pruned ? "" : version.base_body, version.body),
    decideButtons((action) => decidePage(version, action),
      current !== null && h("button", { class: "ds-link link-btn at-end", onclick: () => openPage(version.slug) }, "Read the current page")));
}

// ---- Line diff --------------------------------------------------------------------------------

// A final line end does not start another line.
const splitLines = (text) => (text === "" ? [] : text.replace(/\r\n/g, "\n").replace(/\n$/, "").split("\n"));

// A longest common subsequence over lines, after trimming what both ends share. A change too large
// for the table is shown as every old line removed and every new line added.
function lineDiff(before, after) {
  const a = splitLines(before);
  const b = splitLines(after);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length;
  let endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) { endA--; endB--; }
  const head = a.slice(0, start).map((text) => ({ kind: "same", text }));
  const tail = a.slice(endA).map((text) => ({ kind: "same", text }));
  const x = a.slice(start, endA);
  const y = b.slice(start, endB);
  const n = x.length;
  const m = y.length;
  const middle = [];
  if ((n + 1) * (m + 1) > DIFF_MAX_CELLS) {
    for (const text of x) middle.push({ kind: "del", text });
    for (const text of y) middle.push({ kind: "add", text });
    return head.concat(middle, tail);
  }
  const width = m + 1;
  const table = new Uint32Array((n + 1) * width);
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      table[i * width + j] = x[i] === y[j]
        ? table[(i + 1) * width + j + 1] + 1
        : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
    }
  }
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (x[i] === y[j]) { middle.push({ kind: "same", text: x[i] }); i++; j++; }
    else if (table[(i + 1) * width + j] >= table[i * width + j + 1]) middle.push({ kind: "del", text: x[i++] });
    else middle.push({ kind: "add", text: y[j++] });
  }
  while (i < n) middle.push({ kind: "del", text: x[i++] });
  while (j < m) middle.push({ kind: "add", text: y[j++] });
  return head.concat(middle, tail);
}

function renderDiff(before, after) {
  const lines = lineDiff(before, after);
  const added = lines.filter((line) => line.kind === "add").length;
  const removed = lines.filter((line) => line.kind === "del").length;
  const rows = [];
  let at = 0;
  while (at < lines.length) {
    if (lines[at].kind !== "same") { rows.push(diffLine(lines[at])); at++; continue; }
    let end = at;
    while (end < lines.length && lines[end].kind === "same") end++;
    const keepBefore = at === 0 ? 0 : DIFF_CONTEXT;
    const keepAfter = end === lines.length ? 0 : DIFF_CONTEXT;
    if (end - at > keepBefore + keepAfter + 1) {
      for (let k = at; k < at + keepBefore; k++) rows.push(diffLine(lines[k]));
      const hidden = end - at - keepBefore - keepAfter;
      rows.push(h("div", { class: "diff-gap" }, `${hidden} unchanged line${hidden === 1 ? "" : "s"}`));
      for (let k = end - keepAfter; k < end; k++) rows.push(diffLine(lines[k]));
    } else {
      for (let k = at; k < end; k++) rows.push(diffLine(lines[k]));
    }
    at = end;
  }
  return h("div", { class: "diff-wrap" },
    h("div", { class: "diff-head" },
      h("span", { class: "diff-count add" }, `+${added}`),
      h("span", { class: "diff-count del" }, `-${removed}`),
      h("span", {}, added || removed ? "lines changed" : "The text is unchanged")),
    rows.length > 0 && h("div", { class: "diff", role: "table", "aria-label": "Changes to the page text" }, rows));
}

function diffLine({ kind, text }) {
  const sign = { add: "+", del: "-", same: " " }[kind];
  const label = { add: "Added", del: "Removed", same: "Unchanged" }[kind];
  return h("div", { class: `diff-line ${kind}`, role: "row", "aria-label": label },
    h("span", { class: "diff-sign", "aria-hidden": "true" }, sign),
    h("span", { class: "diff-text" }, text));
}

// ---- Pages ------------------------------------------------------------------------------------

const VERSION_STATUS = {
  active: ["Current", "current"],
  superseded: ["Older", "past"],
  quarantined: ["Waiting for review", "waiting"],
  rejected: ["Rejected", "bad"],
};

// "New page": a name, then the editor opens on an empty page; saving creates it.
// "New page": a name, then the editor opens on an empty page; saving creates it.
function renderNewPage() {
  if (!HAS_EDITOR) return null;
  const scope = S.scope;
  const start = () => openDialog({
    title: "New page",
    intro: `In ${scope}. Your editor opens on an empty page; save and close it to create the page.`,
    fields: [
      { name: "page", label: "Page name", placeholder: "deploy-guide", hint: "Lowercase letters, digits, '.', '_' and '-'. The title goes at the top of the page.",
        check: PAGE_NAME, problem: "Use lowercase letters, digits, '.', '_' and '-', such as deploy-guide." },
    ],
    submit: "Open in editor",
    onSubmit: (slug) => editInEditor(slug, scope),
  });
  return h("button", { class: "ds-btn ds-btn-sm", onclick: start }, "New page");
}

function openPages() {
  openWindow({
    key: "pages", title: "Knowledge", width: 480, height: 600, ui: { filter: "" },
    load: async () => (await api(`pages?${scopeQuery({ limit: PAGE_LIST_LIMIT })}`)).pages,
    view: (win) => {
      const { data: pages, ui } = win;
      const pending = pendingPagesIn(S.scope);
      const waiting = pending > 0 && h("button", { class: "ds-link link-btn", onclick: openReview }, `${plural(pending, "edit")} waiting for review`);
      nameWindow(win, "Knowledge", pages.length >= PAGE_LIST_LIMIT ? `The first ${PAGE_LIST_LIMIT} pages by name` : "Runbooks, guides and other pages");
      if (!pages.length) {
        return empty("No pages yet", !HAS_EDITOR ? "Ask your agent to write one." : "Start one with New page, or let your agent write one.",
          h("div", { class: "ds-empty-action" }, renderNewPage(), waiting));
      }
      const results = h("div", {});
      const fill = () => {
        const needle = ui.filter.trim().toLowerCase();
        const list = pages.filter((page) => !needle || page.title.toLowerCase().includes(needle) || page.slug.includes(needle));
        results.replaceChildren();
        append(results, [list.length ? list.map((page) => h("button", { class: "row", onclick: () => openPage(page.slug) },
          h("div", { class: "row-text" }, page.title),
          h("div", { class: "meta" }, h("span", { class: "slug" }, page.slug), h("span", {}, `version ${page.version}`), h("span", {}, `edited ${ago(page.edited_at)}`))))
          : empty("No match", "No page title or name matches this filter.")]);
      };
      fill();
      return h("div", {},
        h("div", { class: "toolbar" }, pages.length > 8 && searchField("filter-pages", "Filter pages", ui.filter, (text) => { ui.filter = text; fill(); }), renderNewPage(), waiting),
        results);
    },
  });
}

function openPage(slug, version = null) {
  const old = openWindows.get(`page:${slug}`);
  if (old && old.ui.version !== version) {
    old.ui.version = version;
    loadWindow(old).then(() => { old.body.scrollTop = 0; });
  }
  openWindow({
    key: `page:${slug}`, title: slug, width: 860, height: 720, ui: { version },
    load: async ({ ui }) => {
      const path = pagePath(slug);
      const [page, versions] = await Promise.all([api(ui.version ? `${path}?${new URLSearchParams({ version: ui.version })}` : path), api(`${path}/versions`)]);
      return { page, versions: versions.versions };
    },
    view: (win) => {
      nameWindow(win, win.data.page.title, slug);
      return renderPage(win);
    },
  });
}

function renderPage(win) {
  const { page, versions } = win.data;
  const latest = versions.find((item) => item.status === "active");
  const older = win.ui.version !== null && page.status !== "active";
  return h("div", { class: "page-layout" },
    h("article", { class: "page-card" },
      older && h("div", { class: "ds-alert ds-warn" },
        h("span", {}, `You are reading version ${page.version}, which was replaced.`),
        latest && h("button", { class: "ds-link link-btn", onclick: () => openPage(page.slug) }, `Read version ${latest.version}, the current one`)),
      h("div", { class: "toolbar" },
        choices("Page view", [["rendered", "Reading view"], ["markdown", "Markdown"]], S.pageView, (value) => {
          S.pageView = value;
          storageSet(localStorage, "memoryos-page-view", value);
          for (const other of openWindows.values()) if (other.key.startsWith("page:")) drawWindow(other);
        }),
        !older && HAS_EDITOR && h("button", { class: "ds-btn ds-btn-sm", disabled: S.editing === page.slug, onclick: () => editInEditor(page.slug) },
          S.editing === page.slug ? "Open in your editor" : "Open in editor")),
      h("div", { class: "meta" },
        badge(older ? "Older version" : "Current", older ? "past" : "current"),
        h("span", {}, `version ${page.version}`),
        h("span", {}, TRUST[page.trust]?.[0] || page.trust),
        h("span", {}, `by ${writtenBy(page.edited_by)}`),
        h("span", { title: page.edited_at }, `edited ${ago(page.edited_at)}`)),
      page.summary && h("div", { class: "quote" }, h("span", { class: "quote-label" }, "What changed"), page.summary),
      renderPageBody(page.body)),
    h("aside", { class: "versions" }, h("h3", {}, "Versions"), versions.map((item) => renderVersionRow(item, page))));
}

// Rendered markdown with diagrams, or the raw text.
function renderPageBody(body) {
  if (S.pageView === "markdown") return h("pre", { class: "ds-code page-body", "aria-label": "Page text" }, body);
  const rendered = Markdown.render(body);
  rendered.classList.add("page-rendered");
  Markdown.renderMermaid(rendered, isDark());
  return rendered;
}

function renderVersionRow(item, page) {
  const [label, kind] = VERSION_STATUS[item.status] || [item.status, "past"];
  const content = [
    h("div", { class: "version-top" }, h("strong", {}, `Version ${item.version}`), badge(label, kind)),
    h("div", { class: "meta" }, h("span", {}, `by ${writtenBy(item.edited_by)}`), h("span", {}, ago(item.edited_at))),
    item.summary && h("div", { class: "version-summary" }, item.summary),
  ];
  if (item.status === "quarantined") return h("button", { class: "row", title: "Open Review to decide", onclick: openReview }, content);
  if (item.status !== "active" && item.status !== "superseded") return h("div", { class: "row is-past" }, content);
  return h("button", { class: "row", "aria-current": item.version === page.version ? "true" : null, onclick: () => openPage(page.slug, item.status === "active" ? null : item.version) }, content);
}

function openNotes() {
  openWindow({
    key: "notes", title: "Agent notes", width: 480, height: 560, note: "What this agent keeps in mind while it works",
    load: async () => (await api(`agents/${encodeURIComponent(scopeParts(S.scope).name)}/blocks`)).blocks,
    view: ({ data }) => (data.length ? h("div", {}, data.map((block) => h("article", { class: "card" },
      h("h3", { class: "statement" }, sentence(humanize(block.label))),
      h("div", { class: "meta" }, h("span", {}, `version ${block.version}`), h("span", {}, `updated ${ago(block.updated_at)}`),
        h("span", {}, `${block.content.length.toLocaleString()} of ${block.max_chars.toLocaleString()} characters`)),
      h("div", { class: "note-text" }, block.content)))) : empty("No notes", "This agent has not written any working notes.")),
  });
}

// ---- Spaces and settings ----------------------------------------------------------------------

function openSpaces() {
  openWindow({
    key: "spaces", title: "Spaces", note: "Each one is a memory of its own", width: 340, height: 460, left: true,
    view: () => {
      const inKind = (kind) => S.scopes.filter((item) => scopeParts(item.scope).kind === kind && !teamOf(item.scope));
      const part = (title, items, more) => (items.length > 0 || more) && h("section", { class: "group" }, h("h3", { class: "group-title" }, title), items.map(renderSpace), more);
      return h("div", {},
        part("People", inKind("user")), part("Agents", inKind("agent")),
        // A new space starts in the editor of this computer, which a server does not have.
        part("Shared", inKind("shared"), HAS_EDITOR && renderNewSpace()),
        CLOUD && part("Teams", S.scopes.filter((item) => teamOf(item.scope)).sort((a, b) => spaceName(a.scope).localeCompare(spaceName(b.scope))), renderNewTeam()),
        S.truncated && h("p", { class: "help" }, "Showing the 500 most recently used spaces."));
    },
  });
}

function renderSpace(item) {
  const waiting = waitingIn(item);
  return h("button", { class: "row space", title: item.scope, "aria-current": item.scope === S.scope ? "true" : null, onclick: () => selectScope(item.scope) },
    h("span", { class: "row-text" }, spaceName(item.scope)),
    waiting > 0 && badge(`${waiting} to review`, "waiting"),
    h("span", { class: "meta" }, factCount(item.current)));
}

// "New space": a shared space and its first page. The space exists once that page is saved.
function renderNewSpace() {
  const start = () => openDialog({
    title: "New space",
    intro: "A shared space holds knowledge pages, like a team space. It is created when you save its first page.",
    fields: [
      { name: "space", label: "Space name", placeholder: "ops", hint: "Letters, digits, '.', '_' and '-'.", check: SPACE_NAME,
        problem: "Name the space with letters, digits, '.', '_' and '-', such as ops." },
      { name: "page", label: "First page", placeholder: "overview", hint: "Lowercase letters, digits, '.', '_' and '-'.", check: PAGE_NAME,
        problem: "Name the first page with lowercase letters, digits, '.', '_' and '-', such as overview." },
    ],
    submit: "Write first page",
    onSubmit: (space, page) => editInEditor(page, `shared:${space}`),
  });
  return h("button", { class: "ds-btn ds-btn-sm new-space", onclick: start }, "New space");
}

// What the sky shows and how the page looks.
function openView() {
  openWindow({
    key: "view", title: "View", note: "Kept in this browser", width: 330, height: 560,
    view: (win) => {
      const settings = getView();
      const change = (changes) => { setView(changes); sky.refilter(); };
      const toggle = (label, on, pick) => h("label", { class: "switch-line" }, h("span", {}, label),
        h("button", { class: "ds-switch", role: "switch", "aria-checked": on ? "true" : "false", "aria-label": label,
          onclick: (event) => { const next = event.currentTarget.getAttribute("aria-checked") !== "true"; event.currentTarget.setAttribute("aria-checked", String(next)); pick(next); } }));
      const slider = (key, label, min, max, step, then) => h("label", { class: "slider-line" }, h("span", {}, label),
        h("input", { type: "range", min, max, step, value: String(settings[key]), oninput: (event) => { setView({ [key]: Number(event.target.value) }); then(); } }));
      const kinds = new Map();
      for (const thing of sky.things()) kinds.set(thing.kind, (kinds.get(thing.kind) || 0) + 1);
      const theme = storageGet(localStorage, "memoryos-theme") || "system";
      return h("div", {},
        h("section", { class: "section" }, h("h3", {}, "Colors"),
          choices("Colors", [["system", "Like the system"], ["dark", "Dark"], ["light", "Light"]], theme, (value) => { setTheme(value); drawWindow(win); })),
        h("section", { class: "section" }, h("h3", {}, "Facts and lines"),
          toggle("Replaced facts", settings.past, (past) => change({ past })),
          toggle("Lines for facts that only mention both", settings.mentions, (mentions) => change({ mentions })),
          slider("minFacts", "Only lines with many facts", 1, 20, 1, () => sky.refilter())),
        h("section", { class: "section" }, h("h3", {}, "Look"),
          slider("pointSize", "Size of points", 0.5, 2.5, 0.05, sky.wake),
          slider("labels", "Number of names", 0.5, 3, 0.05, sky.wake),
          toggle("Slow movement", settings.motion, (motion) => { setView({ motion }); sky.wake(); })),
        kinds.size > 1 && h("section", { class: "section" }, h("h3", {}, "Kinds to show"),
          [...kinds].sort((a, b) => b[1] - a[1]).map(([kind, count]) => toggle(`${sentence(humanize(kind))} (${count})`, !settings.hidden.includes(kind),
            (on) => change({ hidden: on ? settings.hidden.filter((item) => item !== kind) : [...settings.hidden, kind] })))),
        h("div", { class: "actions" },
          h("button", { class: "ds-btn ds-btn-sm", onclick: () => { setView({ ...VIEW_DEFAULTS, hidden: [] }); sky.refilter(); drawWindow(win); } }, "Use the defaults"),
          h("button", { class: "ds-btn ds-btn-sm", onclick: () => refresh(false) }, "Check for new facts")));
    },
  });
}
