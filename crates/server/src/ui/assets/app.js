"use strict";

// Fact and page text is untrusted. Everything reaches the page through h(), which only ever sets text
// nodes and attributes, so a planted statement cannot become markup.
//
// This file holds the state, the calls to the server and the frame of the page: the sky, the bar at
// the top and the dock. sky.js draws the sky, windows.js the windows, views.js what is in them, and
// account.js the pages of a server with accounts.

const SVG_NS = "http://www.w3.org/2000/svg";
const REFRESH_MS = 30000;
const FACTS_PER_CALL = 500;
const SKY_FACTS = 5000;
const THING_FACTS = 500;
const PAGE_LIST_LIMIT = 500;
const INSIGHT_LIMIT = 500;
const DIFF_CONTEXT = 3;
const DIFF_MAX_CELLS = 4000000;
const VERSION_CONFLICT = "The page changed since this edit; reject it and ask for a new edit.";
const PAGE_NAME = /^[a-z0-9][a-z0-9._-]{0,127}$/;
const SPACE_NAME = /^[A-Za-z0-9_.-]{1,128}$/;

const S = {
  token: "",
  scopes: [],
  truncated: false,
  scope: null,
  health: null,
  offline: null,
  // The newest facts of the open space, what the sky draws. `loaded` is the space they belong to.
  facts: [],
  factsLeft: false,
  loaded: null,
  pageConflicts: new Set(),
  pendingPages: new Map(),
  pendingInsights: new Map(),
  editing: null,
  pageView: "rendered",
  signature: "",
};
let sky = null;

// ---- Small helpers ----------------------------------------------------------------------------

function h(tag, props, ...children) {
  const el = document.createElement(tag);
  applyProps(el, props);
  append(el, children);
  return el;
}

function applyProps(el, props) {
  for (const [key, value] of Object.entries(props || {})) {
    if (value === null || value === undefined || value === false) continue;
    if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
    else if (key === "class") el.setAttribute("class", value);
    else if (key === "css") for (const [p, v] of Object.entries(value)) el.style.setProperty(p, v);
    else if (key === "value") el.value = value;
    else el.setAttribute(key, value === true ? "true" : String(value));
  }
}

function append(el, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    el.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
}

function icon(path) {
  const s = (tag, props, children) => { const el = document.createElementNS(SVG_NS, tag); applyProps(el, props); append(el, [children]); return el; };
  return s("svg", { viewBox: "0 0 24 24", fill: "none", stroke: "currentColor", "stroke-width": 2, "stroke-linecap": "round", "stroke-linejoin": "round", "aria-hidden": "true" },
    path.map((d) => s("path", { d })));
}

const SEARCH = ["M21 21l-4.3-4.3", "M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14z"];

function storageGet(store, key) {
  try { return store.getItem(key); } catch { return null; }
}

function storageSet(store, key, value) {
  try { store.setItem(key, value); } catch { /* the page works without it */ }
}

function toast(message, bad) {
  const el = h("div", { class: bad ? "toast bad" : "toast" }, message);
  document.getElementById("toasts").append(el);
  setTimeout(() => el.remove(), bad ? 6000 : 3000);
}

const dateFormat = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "short", day: "numeric" });

function date(text) {
  return text ? dateFormat.format(new Date(text)) : "";
}

function ago(text) {
  if (!text) return "";
  const seconds = (Date.now() - new Date(text).getTime()) / 1000;
  const units = [[31536000, "year"], [2592000, "month"], [86400, "day"], [3600, "hour"], [60, "minute"]];
  for (const [size, name] of units) {
    if (Math.abs(seconds) >= size) {
      const n = Math.round(Math.abs(seconds) / size);
      const word = `${n} ${name}${n === 1 ? "" : "s"}`;
      return seconds >= 0 ? `${word} ago` : `in ${word}`;
    }
  }
  return "just now";
}

const humanize = (text) => String(text || "").replace(/[_-]+/g, " ");
const factCount = (count) => `${count.toLocaleString()} fact${count === 1 ? "" : "s"}`;
const sentence = (text) => text.replace(/^./, (letter) => letter.toUpperCase());

const TRUST = {
  system: ["System", "Set by the system. The highest level of trust."],
  user: ["Confirmed", "Came from a person, or a person approved it."],
  agent: ["Agent", "Your coding agent decided to remember this. Its model also reads outside content, so writes about people and shared knowledge wait for review."],
  external: ["Outside source", "Came from outside content. The lowest level of trust."],
};

function factStatus(fact) {
  const now = Date.now();
  if (fact.status === "quarantined") return { key: "waiting", label: "Waiting for review", kind: "waiting" };
  if (fact.status === "rejected") return { key: "rejected", label: "Rejected", kind: "bad" };
  if (fact.invalidated_at && new Date(fact.invalidated_at).getTime() <= now) return { key: "retracted", label: "Retracted", kind: "bad" };
  if (new Date(fact.valid_from).getTime() > now) return { key: "later", label: "Starts later", kind: "past" };
  if (fact.valid_to && new Date(fact.valid_to).getTime() <= now) {
    return { key: "past", label: fact.superseded_by ? "Replaced" : "Ended", kind: "past" };
  }
  if (fact.expires_at && new Date(fact.expires_at).getTime() <= now) return { key: "past", label: "Expired", kind: "past" };
  return { key: "current", label: "True now", kind: "current" };
}

function scopeParts(scope) {
  const at = scope.indexOf(":");
  return { kind: scope.slice(0, at), name: scope.slice(at + 1) };
}

const current = () => S.scopes.find((item) => item.scope === S.scope) || null;

// Page versions and insights waiting for review, which the server counts apart from facts.
const pendingPagesIn = (scope) => S.pendingPages.get(scope) || 0;
const pendingInsightsIn = (scope) => S.pendingInsights.get(scope) || 0;
const waitingIn = (summary) => summary.quarantined + pendingPagesIn(summary.scope) + pendingInsightsIn(summary.scope);
const pagePath = (slug) => `pages/${encodeURIComponent(S.scope)}/${encodeURIComponent(slug)}`;

// ---- API --------------------------------------------------------------------------------------

async function api(path, options) {
  let response;
  try {
    response = await fetch(`/api/${path}`, {
      method: options?.method || "GET",
      headers: { "X-MemoryOS-UI": S.token, "Content-Type": "application/json" },
      body: options?.body ? JSON.stringify(options.body) : undefined,
    });
  } catch {
    throw Object.assign(new Error(CLOUD ? "Cannot reach the server. Check your connection." : STANDALONE ? "The local server is not running. Start it with: memoryos start" : "This page lost its connection. Is `memoryos ui` still running?"), { status: 0 });
  }
  const text = await response.text();
  let body = null;
  try { body = text ? JSON.parse(text) : null; } catch { /* reported below */ }
  if (!response.ok) {
    throw Object.assign(new Error(body?.error?.message || `Request failed with status ${response.status}`), {
      status: response.status,
      code: body?.error?.code,
      body,
    });
  }
  return body;
}

const scopeQuery = (extra) => new URLSearchParams({ scope: S.scope, ...extra }).toString();

// `memoryos setup` keeps an image it already built, so a newer command can meet an older server.
async function loadScopes() {
  const [body, pending, pendingInsights] = await Promise.all([
    api("scopes").catch((error) => {
      if (error.status !== 404) throw error;
      throw Object.assign(new Error("Your server is older than this page. Update it with: docker compose -f ~/.config/memoryos/docker-compose.yml up -d --build"), { status: 0 });
    }),
    loadPendingPages(),
    loadPendingInsights(),
  ]);
  S.scopes = body.scopes;
  S.truncated = body.truncated;
  S.pendingPages = pending;
  S.pendingInsights = pendingInsights;
  // A scope whose only page waits for its first review is not in the scope list. Show it anyway.
  for (const scope of pending.keys()) {
    if (!S.scopes.some((item) => item.scope === scope)) {
      S.scopes.push(emptySpace(scope));
    }
  }
  // Nor is a team nobody saved anything to yet.
  for (const { slug } of (CLOUD && account?.teams) || []) {
    if (!S.scopes.some((item) => item.scope === TEAM_SPACE + slug)) S.scopes.push(emptySpace(TEAM_SPACE + slug));
  }
  if (!S.scope || !current()) S.scope = S.scopes[0]?.scope ?? null;
}

// Counts per scope. Empty for a key that cannot review and for a server from before pages.
async function loadPendingPages() {
  const counts = new Map();
  try {
    const body = await api(`pages/quarantine?${new URLSearchParams({ scopes: "*", limit: 200 })}`);
    for (const version of body.versions) counts.set(version.scope, (counts.get(version.scope) || 0) + 1);
  } catch {
    // The fact counts still show. The review list itself reports real failures.
  }
  return counts;
}

// Quarantined insights per scope. Empty for a key that cannot review and for a server from before
// insights.
async function loadPendingInsights() {
  const counts = new Map();
  try {
    const body = await api(`insights/quarantine?${new URLSearchParams({ scopes: "*", limit: 200 })}`);
    for (const insight of body.insights) counts.set(insight.scope, (counts.get(insight.scope) || 0) + 1);
  } catch {
    // As for pages: the review list reports real failures.
  }
  return counts;
}

async function loadHealth() {
  try {
    const response = await fetch("/api/status", { headers: { "X-MemoryOS-UI": S.token } });
    S.health = await response.json();
  } catch {
    S.health = null;
  }
}

// Everything held back in the open space. `denied` when this key cannot review.
async function loadReview() {
  const [facts, pages, insights] = await Promise.all([reviewFacts(), reviewPages(), reviewInsights()]);
  return { facts: facts || [], pages, insights, denied: facts === null };
}

async function reviewFacts() {
  try {
    const body = await api(`quarantine?${new URLSearchParams({ scopes: S.scope, limit: 200 })}`);
    return await Promise.all(body.facts.map(async (fact) => {
      const [replaces, source] = await Promise.all([
        fact.pending_supersede_of ? api(`facts/${fact.pending_supersede_of}`).catch(() => null) : null,
        fact.source_episode_ids[0] ? api(`episodes/${fact.source_episode_ids[0]}`).catch(() => null) : null,
      ]);
      return { fact, replaces, source };
    }));
  } catch (error) {
    if (error.status !== 403) throw error;
    return null;
  }
}

// Each pending version with the page's current version number, so an edit made over an older
// version is flagged before anyone presses Approve.
async function reviewPages() {
  let body;
  try {
    body = await api(`pages/quarantine?${new URLSearchParams({ scopes: S.scope, limit: 200 })}`);
  } catch (error) {
    // 403: a key that cannot review, reported with the facts. 404: a server from before pages.
    if (error.status === 403 || error.status === 404) return [];
    throw error;
  }
  const slugs = [...new Set(body.versions.map((version) => version.slug))];
  const currents = new Map(await Promise.all(slugs.map(async (slug) => {
    const page = await api(pagePath(slug)).catch(() => null);
    return [slug, page ? page.version : null];
  })));
  return body.versions.map((version) => ({ version, current: currents.get(version.slug) ?? null }));
}

// Each quarantined insight with its sources as they are now, and the insight it would replace.
async function reviewInsights() {
  let body;
  try {
    body = await api(`insights/quarantine?${new URLSearchParams({ scopes: S.scope, limit: 200 })}`);
  } catch (error) {
    // 403: a key that cannot review, reported with the facts. 404: a server from before insights.
    if (error.status === 403 || error.status === 404) return [];
    throw error;
  }
  return Promise.all(body.insights.map(async (insight) => {
    const [detail, replaces] = await Promise.all([
      api(`insights/${insight.id}`).catch(() => null),
      insight.pending_supersede_of ? api(`insights/${insight.pending_supersede_of}`).catch(() => null) : null,
    ]);
    return { insight, sources: detail?.source_views ?? null, replaces };
  }));
}

// ---- The open space ---------------------------------------------------------------------------

// Loads the graph and the newest facts of the open space. A space opened just now fills the sky as
// the facts come in; after that, `arrive` lets only what is new fly in.
async function loadSpace() {
  const { scope } = S;
  if (!scope) { S.facts = []; S.loaded = null; sky.clear(); return; }
  const arrive = S.loaded === scope;
  const [graph] = await Promise.all([
    api(`graph?${scopeQuery()}`).catch((error) => {
      if (error.status !== 404) throw error;
      return { nodes: [], links: [] };
    }),
    CLOUD && teamOf(scope) && loadPeople(teamOf(scope).slug),
  ]);
  let facts = [];
  let more = true;
  while (more && facts.length < SKY_FACTS) {
    const params = { state: "all", limit: FACTS_PER_CALL };
    if (facts.length) params.before = facts[facts.length - 1].id;
    const page = (await api(`facts?${scopeQuery(params)}`)).facts;
    // Another space was opened while this one loaded.
    if (S.scope !== scope) return;
    facts = facts.concat(page);
    more = page.length === FACTS_PER_CALL;
    if (!arrive && facts.length === page.length && more) sky.setData({ facts, graph, scope, arrive: false });
  }
  S.facts = facts;
  S.factsLeft = more;
  S.loaded = scope;
  S.offline = null;
  sky.setData({ facts, graph, scope, arrive });
}

function guarded(work, { quiet } = {}) {
  return work().catch(async (error) => {
    if (CLOUD && error.status === 401) showSignIn();
    else if (CLOUD && await leftTeam(error)) return;
    // With no facts on the page yet, any failure stays in view with a way to try again.
    else if (error.status === 0 || error.code === "server_unreachable" || error.status === 401 || S.loaded !== S.scope) {
      S.offline = error.message;
      drawFrame();
    } else if (!quiet) {
      toast(error.message, true);
    }
  });
}

// Windows about the account stay open when another space is opened; the rest are about the old one.
function selectScope(scope) {
  if (S.scope !== scope || S.loaded !== scope) {
    closeWindows((win) => win.key === "account" || win.key === "view" || win.key === "team" && scope === TEAM_SPACE + team?.slug);
    S.scope = scope;
    S.facts = [];
    S.loaded = null;
    sky.clear();
    document.getElementById("ask").value = "";
  } else {
    closeWindow(openWindows.get("spaces"));
  }
  drawFrame();
  return guarded(async () => { await loadSpace(); drawFrame(); });
}

// After a change made here: the counts, the sky and every open window as they are now.
async function reload() {
  await loadScopes();
  await Promise.all([loadSpace(), loadWindows()]);
  redraw("spaces");
  S.signature = countsSignature();
  drawFrame();
}

// "Open in editor": the local UI server opens the page in the editor `memoryos ui` was started
// with, and saves a new version when it closes. The editor is
// another program that tells nobody when it closes, so this asks until then.
async function editInEditor(slug, scope = S.scope) {
  const query = new URLSearchParams({ scope, slug });
  const local = async (method) => {
    const response = await fetch(method === "POST" ? "/local/edit" : `/local/edit?${query}`, {
      method,
      headers: { "X-MemoryOS-UI": S.token, "Content-Type": "application/json" },
      body: method === "POST" ? JSON.stringify({ scope, slug }) : undefined,
    });
    const body = await response.json().catch(() => null);
    if (!response.ok) throw new Error(body?.error?.message || `Request failed with status ${response.status}`);
    return body;
  };
  try {
    const started = await local("POST");
    S.editing = slug;
    redraw(`page:${slug}`);
    toast(`Opened in ${started.editor}. Save and close it to make a new version.`);
    for (;;) {
      await new Promise((resolve) => setTimeout(resolve, 1500));
      const status = await local("GET");
      if (status.editing) continue;
      if (status.error) toast(status.error, true);
      else if (status.saved) toast(status.saved);
      break;
    }
  } catch (error) {
    toast(error.message, true);
  }
  if (S.editing === slug) S.editing = null;
  await guarded(reload);
  redraw(`page:${slug}`);
  if (scope === S.scope) return;
  // A new space exists once its first page is saved. Show it, or say why it is not there.
  if (S.scopes.some((item) => item.scope === scope)) {
    await selectScope(scope);
    openPages();
  } else {
    toast(`${scope} was not created: nothing was saved`, true);
  }
}

const pendingKey = (version) => `${version.page_id}/${version.version}`;

async function decidePage(version, action) {
  await guarded(async () => {
    try {
      await api(`pages/quarantine/${version.page_id}/${version.version}/${action}`, { method: "POST" });
    } catch (error) {
      if (error.code !== "version_conflict") throw error;
      S.pageConflicts.add(pendingKey(version));
      redraw("review");
      toast(VERSION_CONFLICT, true);
      return;
    }
    S.pageConflicts.delete(pendingKey(version));
    toast(action === "approve" ? "Approved. This is now the page your agent reads." : "Rejected. The page stays as it was.");
    await reload();
  });
}

async function decide(id, action) {
  await guarded(async () => {
    await api(`quarantine/${id}/${action}`, { method: "POST" });
    toast(action === "approve" ? "Approved. Your agent can now recall this." : "Rejected. It will not be recalled.");
    if (action === "reject") closeWindow(openWindows.get(`fact:${id}`));
    await reload();
  });
}

async function decideInsight(id, action) {
  await guarded(async () => {
    const insight = await api(`insights/quarantine/${id}/${action}`, { method: "POST" });
    if (action === "reject") toast("Rejected. Your agent will not be shown this.");
    else if (insight?.status === "stale") toast("Approved, but a source changed since, so it is out of date until your agent looks again.");
    else toast("Approved. Your agent can now recall this.");
    await reload();
  });
}

function retireInsight(insight) {
  openDialog({
    title: "Retire this insight",
    intro: "Your agent stops seeing it, and insights built on it go out of date until your agent looks at them again. This cannot be undone.",
    fields: [
      { name: "reason", label: "Why it is no longer true", placeholder: "We moved off this setup", hint: "Up to 500 characters. Kept in the audit log.",
        check: /^[\s\S]{1,500}$/, problem: "Say why in 1 to 500 characters." },
    ],
    submit: "Retire",
    onSubmit: (reason) => guarded(async () => {
      await api(`insights/${insight.id}/retire`, { method: "POST", body: { reason } });
      toast("Retired. Your agent will not be shown this again.");
      await reload();
    }),
  });
}

// What a quiet refresh compares to decide whether the open tab needs loading again.
const countsSignature = () => JSON.stringify([S.scopes, [...S.pendingPages], [...S.pendingInsights], account?.teams]);

async function refresh(quiet) {
  await guarded(async () => {
    // The teams first: the list of spaces shows them.
    if (CLOUD && !(await loadAccount())) return showSignIn();
    await Promise.all([loadScopes(), loadHealth()]);
    const changed = Boolean(S.offline) || countsSignature() !== S.signature;
    S.offline = null;
    if (changed || !quiet) await reload(); else drawFrame();
    if (!quiet) toast("Up to date");
  });
}

// ---- The frame --------------------------------------------------------------------------------

// Draws `el` again only when what it shows changed, so focus and hover stay where they are.
function drawPart(id, shows, draw) {
  const el = document.getElementById(id);
  const seen = JSON.stringify(shows);
  if (!el || el.dataset.shows === seen) return;
  el.dataset.shows = seen;
  const label = el.contains(document.activeElement) ? document.activeElement.dataset.name : null;
  el.replaceChildren();
  append(el, [draw()]);
  if (label) el.querySelector(`[data-name="${label}"]`)?.focus();
}

// What this page shows: the address it needs, the sign-in, or the memory.
function render() {
  const app = document.getElementById("app");
  if (!S.token) {
    app.replaceChildren(h("main", { class: "sign-in" }, h("div", { class: "ds-panel sign-in-card" }, h("h1", {}, "This page needs its address"),
      h("p", {}, "Run ", h("code", {}, "memoryos ui"), " and open the full address it prints."))));
    return;
  }
  if (CLOUD && !account) {
    sky?.clear();
    sky = null;
    app.replaceChildren(renderSignIn());
    return;
  }
  if (!sky) buildFrame(app);
  drawFrame();
}

function buildFrame(app) {
  const canvas = h("canvas", { id: "sky", role: "img", "aria-label": "Everything this memory knows, as points of light" });
  const keys = h("div", { id: "sky-keys", role: "group", "aria-label": "People and things" });
  const tip = h("div", { id: "tip", class: "glass", hidden: true });
  const playButton = h("button", { class: "ds-btn ds-btn-sm play", onclick: () => sky.play() }, "Play history");
  const slider = h("input", { type: "range", id: "day", min: 0, max: 1000, value: "1000", "aria-label": "Show the memory as it was on a day", oninput: (event) => sky.setDay(event.target.value / 1000) });
  const day = h("output", { for: "day" }, "Today");
  const forms = h("div", { id: "forms" });
  const drawForms = (form) => forms.replaceChildren(choices("Arrange the facts", [["thing", "By thing"], ["time", "By time"], ["link", "By link"]], form, (next) => {
    storageSet(localStorage, "memoryos-form", next);
    closeWindow(openWindows.get("ask"));
    sky.arrange(next);
    drawForms(next);
    forms.querySelector("[aria-checked=true]").focus();
  }));
  app.replaceChildren(h("main", { class: "stage" },
    canvas, keys,
    h("header", { class: "top" },
      h("div", { id: "space" }), h("nav", { id: "tools", "aria-label": "Pages" })),
    h("div", { id: "notice" }), h("div", { id: "windows" }),
    h("div", { class: "dock glass", id: "dock" },
      h("div", { id: "offers", role: "listbox", "aria-label": "Things with this name", hidden: true }),
      h("div", { class: "ds-search" }, icon(SEARCH),
        h("input", {
          id: "ask", class: "ds-input", type: "search", autocomplete: "off", placeholder: "Ask this memory anything", "aria-label": "Ask this memory",
          oninput: drawOffers, onfocus: drawOffers, onkeydown: askKey, onblur: () => setTimeout(hideOffers, 150),
        })),
      h("div", { class: "dock-row" }, forms, playButton, slider, day)),
    tip));
  sky = createSky({
    canvas, keys, tip,
    on: {
      thing: openThing, fact: openFact, link: openLink,
      day: (share, label) => { slider.value = String(share * 1000); day.textContent = label; },
      play: (running) => { playButton.textContent = running ? "Pause" : "Play history"; },
    },
  });
  sky.setTheme(isDark());
  const form = storageGet(localStorage, "memoryos-form");
  if (["time", "link"].includes(form)) sky.arrange(form);
  drawForms(sky.mode());
  new ResizeObserver(windowsChanged).observe(document.getElementById("dock"));
  windowsChanged();
}

// The sky moves its middle into the space that the windows leave free.
function windowsChanged() {
  const dock = document.getElementById("dock");
  if (!sky || !dock) return;
  const front = frontWindow();
  const bottom = innerHeight - dock.getBoundingClientRect().top + 12;
  if (NARROW.matches) {
    sky.setInset({ top: 110, right: 0, left: 0, bottom: front ? Math.max(bottom, front.el.offsetHeight) : bottom });
    return;
  }
  // Only windows that stand at the right edge take room; others lie over the sky.
  const edge = [...openWindows.values()].map((win) => win.el.getBoundingClientRect()).filter((box) => box.right > innerWidth - 60 && box.width < innerWidth / 2);
  sky.setInset({ top: 80, left: 0, bottom, right: edge.length ? innerWidth - Math.min(...edge.map((box) => box.left)) : 0 });
}

function drawFrame() {
  if (!sky) return;
  const summary = current();
  const team = summary && teamOf(summary.scope);
  const insights = typeof summary?.insights === "number" ? summary.insights : null;
  const waiting = summary && reviewsHere(summary.scope) ? waitingIn(summary) : null;
  drawPart("space", summary && [spaceName(summary.scope), summary.current, summary.entities, Boolean(team), S.scopes.length], () => summary && [
    h("h1", {}, spaceName(summary.scope)),
    h("p", {}, `${factCount(summary.current)} about ${plural(summary.entities, "thing")}`, " ",
      h("button", { class: "ds-link link-btn", "data-name": "spaces", onclick: openSpaces }, "Switch space"))]);
  const page = (name, text, open, count, tone) => h("button", { class: "ds-btn", "data-name": name, onclick: open }, text, count > 0 && h("span", { class: `ds-count${tone ? " attention" : ""}` }, count.toLocaleString()));
  drawPart("tools", [summary?.scope, summary?.pages, insights, waiting, summary?.blocks > 0, account?.user.display_name], () => [
    summary && [
      page("facts", "All facts", () => openFacts()),
      page("pages", "Knowledge", openPages, summary.pages),
      insights !== null && page("insights", "Insights", openInsights, insights),
      waiting !== null && page("review", "Review", openReview, waiting, true),
      summary.blocks > 0 && page("notes", "Agent notes", openNotes),
      team && page("team", "Members", () => openTeam(team.slug)),
    ],
    page("view", "View", openView),
    CLOUD && account && page("account", "Account", openAccount)]);
  const healthy = !S.health || S.health.status === "ready";
  const blank = !S.offline && (!summary || (S.loaded === summary.scope && !S.facts.length));
  const loading = !S.offline && Boolean(summary) && S.loaded !== summary.scope;
  drawPart("notice", [S.offline, healthy, blank, loading, summary?.scope], () => [
    loading && h("p", { class: "arriving", role: "status" }, "Loading the facts"),
    S.offline ? h("div", { class: "ds-alert ds-bad", role: "alert" }, h("div", { class: "ds-alert-main" }, S.offline), h("button", { class: "ds-btn ds-btn-sm", onclick: () => refresh(false) }, "Try again"))
      : !healthy && h("div", { class: "ds-alert ds-warn", role: "status" }, S.health.database === "ok" ? "The search model is still loading. Answers can be less exact for a moment." : "The server cannot reach its database."),
    blank && welcome()]);
}

function welcome() {
  return h("div", { class: "welcome" }, h("h2", {}, "Nothing remembered yet"),
    CLOUD ? [h("p", {}, "Connect the computer where your agent runs. What it remembers shows up here."), connectSteps()]
      : h("p", {}, "Work with your agent and ask it to remember something. It will show up here."));
}

// ---- Asking -----------------------------------------------------------------------------------

// Things whose name holds the text. They open with a click or the arrow keys; Enter asks the memory.
function drawOffers() {
  const box = document.getElementById("offers");
  const text = document.getElementById("ask").value.trim().toLowerCase();
  const found = text ? sky.things().filter((thing) => thing.name.toLowerCase().includes(text))
    .sort((a, b) => b.name.toLowerCase().startsWith(text) - a.name.toLowerCase().startsWith(text) || b.facts - a.facts).slice(0, 5) : [];
  box.replaceChildren(...found.map((thing) => h("button", { class: "row", role: "option", tabindex: "-1", onclick: () => { hideOffers(); document.getElementById("ask").value = ""; openThing(thing.id); } },
    h("span", { class: "row-text" }, thing.name), h("span", { class: "meta" }, `${sentence(humanize(thing.kind))}, ${factCount(thing.facts)}`))));
  box.hidden = !found.length;
  if (!text) closeWindow(openWindows.get("ask"));
}

function hideOffers() {
  const box = document.getElementById("offers");
  if (box) box.hidden = true;
}

function askKey(event) {
  const rows = [...document.getElementById("offers").children];
  const at = rows.findIndex((row) => row.getAttribute("aria-selected") === "true");
  if ((event.key === "ArrowDown" || event.key === "ArrowUp") && rows.length) {
    event.preventDefault();
    const next = event.key === "ArrowUp" ? (at <= 0 ? rows.length : at) - 1 : (at + 1) % rows.length;
    rows.forEach((row, i) => row.setAttribute("aria-selected", i === next ? "true" : "false"));
  } else if (event.key === "Enter" && !event.isComposing) {
    if (at >= 0) { rows[at].click(); return; }
    hideOffers();
    if (event.target.value.trim()) openAnswers(event.target.value.trim());
  } else if (event.key === "Escape") {
    event.stopPropagation();
    hideOffers();
    if (openWindows.has("ask")) closeWindow(openWindows.get("ask"));
    event.target.value = "";
    event.target.blur();
  }
}

// ---- Start ------------------------------------------------------------------------------------

const systemDark = matchMedia("(prefers-color-scheme: dark)");

function isDark() {
  const { theme } = document.documentElement.dataset;
  return theme === "dark" || (!theme && systemDark.matches);
}

function setTheme(theme) {
  if (theme === "dark" || theme === "light") document.documentElement.dataset.theme = theme;
  else delete document.documentElement.dataset.theme;
  storageSet(localStorage, "memoryos-theme", theme);
  sky?.setTheme(isDark());
}
systemDark.addEventListener("change", () => sky?.setTheme(isDark()));

document.addEventListener("keydown", (event) => {
  // Esc in an open dialog closes only the dialog.
  if (!sky || document.querySelector("dialog[open]")) return;
  if (event.key === "Escape") {
    if (openWindows.size) closeWindow(frontWindow()); else sky.setFocus(null);
    return;
  }
  if (/^(INPUT|SELECT|TEXTAREA)$/.test(event.target.tagName) || event.metaKey || event.ctrlKey || event.altKey) return;
  if (event.key === "/") { event.preventDefault(); document.getElementById("ask").focus(); }
  if (["1", "2", "3"].includes(event.key)) document.querySelectorAll("#forms button")[Number(event.key) - 1].click();
  if (event.key === "+" || event.key === "=") sky.zoom(1.25);
  if (event.key === "-") sky.zoom(0.8);
});

// Pasting the new address after `memoryos ui` restarts changes only the fragment, so nothing reloads.
addEventListener("hashchange", () => { if (/t=/.test(location.hash)) location.reload(); });

async function start() {
  S.pageView = storageGet(localStorage, "memoryos-page-view") === "markdown" ? "markdown" : "rendered";
  setTheme(storageGet(localStorage, "memoryos-theme") || "system");
  const match = location.hash.match(/t=([^&]+)/);
  if (CLOUD) {
    // The session is a cookie this script cannot read. The header only shows the request is ours.
    S.token = "page";
    readSignInProblem();
    readInvite();
    await guarded(loadAccount);
  } else if (STANDALONE) {
    S.token = "page";
  } else if (match) {
    S.token = decodeURIComponent(match[1]);
    storageSet(sessionStorage, "memoryos-token", S.token);
    history.replaceState(null, "", location.pathname);
  } else {
    S.token = storageGet(sessionStorage, "memoryos-token") || "";
  }
  render();
  if (!S.token || (CLOUD && !account)) return;
  await guarded(async () => {
    await Promise.all([loadScopes(), loadHealth()]);
    S.signature = countsSignature();
    drawFrame();
    await loadSpace();
    drawFrame();
  });
  await offerInvite();
  const signedOut = () => CLOUD && !account;
  // The API has no way to announce a change, so an open page asks for the counts now and then.
  setInterval(() => { if (!document.hidden && !signedOut()) refresh(true); }, REFRESH_MS);
  addEventListener("focus", () => { if (!signedOut()) refresh(true); });
  // An invite link opened in this tab changes only the end of the address, which loads nothing.
  if (CLOUD) addEventListener("hashchange", () => { readInvite(); offerInvite(); });
}

start();
