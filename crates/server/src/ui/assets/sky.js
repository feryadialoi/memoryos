"use strict";

// The memory sky (specs/memory-sky.md): every fact is a point of light, drawn on one canvas. The same
// points take three forms: "thing" (a cluster per person or thing), "time" and "link" (a ring).
// Each point eases toward its place in every frame, so a new form, a new fact or a filter is a
// movement and never a redraw of the page. app.js owns the data; this file owns what is on the canvas.

const DAY_MS = 86400000;
const GOLDEN = Math.PI * (3 - Math.sqrt(5));
const RING = 250;
const REST_AFTER_MS = 60000;
// The distance of the eye, in world units: what is nearer is drawn larger.
const EYE = 1100;

// What the sky shows and how, kept in this browser.
const VIEW_DEFAULTS = { hidden: [], past: true, mentions: true, minFacts: 1, pointSize: 1, labels: 1, motion: true };
let viewSettings = null;

function getView() {
  if (!viewSettings) {
    let saved = {};
    try { saved = JSON.parse(storageGet(localStorage, "memoryos-view") || "{}") || {}; } catch { saved = {}; }
    viewSettings = { ...VIEW_DEFAULTS };
    for (const [key, value] of Object.entries(saved)) {
      const fallback = VIEW_DEFAULTS[key];
      if (fallback === undefined) continue;
      if (Array.isArray(fallback) ? Array.isArray(value) && value.every((item) => typeof item === "string")
        : typeof value === typeof fallback && (typeof value !== "number" || Number.isFinite(value))) viewSettings[key] = value;
    }
  }
  return viewSettings;
}

function setView(changes) {
  Object.assign(getView(), changes);
  storageSet(localStorage, "memoryos-view", JSON.stringify(viewSettings));
}

const shorten = (text, size) => (text.length > size ? `${text.slice(0, size - 1).trimEnd()}…` : text);

// `on` holds the callbacks: thing(id), fact(id), link(link), day(share, label) and play(running).
function createSky({ canvas, keys, tip, on }) {
  const ctx = canvas.getContext("2d");
  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const settings = getView();
  const cam = { x: 0, y: 0, z: 0, s: 0.3, yaw: -0.9, pitch: 0.18, cx: innerWidth / 2, cy: innerHeight / 2 };
  const to = { ...cam, s: 1, yaw: 0 };
  let width = 0;
  let height = 0;
  let inset = { top: 80, right: 0, bottom: 150, left: 0 };

  let points = [];
  let things = new Map();
  let links = [];
  let groups = [];
  let marks = [];
  let mode = "thing";
  let placesKey = "";
  let focus = null;
  let hover = null;
  let hoverLink = null;
  let picked = null;
  let hits = null;
  let drawnLinks = [];

  let first = Date.now() - DAY_MS;
  let end = Date.now();
  let day = Infinity;
  let playing = false;

  let raf = 0;
  let last = 0;
  let touched = performance.now();
  let drift = 0;
  let spin = 0;
  let turn = 0;
  let frames = 0;

  // ---- Data ------------------------------------------------------------------------------------

  const time = (text) => (text ? new Date(text).getTime() : null);
  // Two even numbers from 0 to 1 out of the random end of an id, so a point keeps its place.
  const spreadOf = (id) => {
    const tail = id.replace(/-/g, "").slice(-12);
    return [parseInt(tail.slice(0, 6), 16) / 0x1000000 || 0, parseInt(tail.slice(6), 16) / 0x1000000 || 0];
  };

  // Takes the facts and the graph of a space. `arrive` lets facts not seen before fly in and glow.
  function setData({ facts, graph, scope, arrive }) {
    const known = new Map(points.map((point) => [point.id, point]));
    const now = Date.now();
    placesKey = `memoryos-places:${scope}`;
    things = new Map(graph.nodes.map((node) => [node.id, { id: node.id, name: node.name, kind: node.kind, facts: node.facts, links: new Map() }]));
    end = now;
    points = facts.map((fact) => {
      if (!things.has(fact.subject_id)) things.set(fact.subject_id, { id: fact.subject_id, name: fact.subject_name, kind: fact.subject_kind, facts: 0, links: new Map() });
      let point = known.get(fact.id);
      if (!point) {
        const [a, b] = spreadOf(fact.id);
        const far = arrive ? 1.1 * Math.max(width, height) / cam.s : 60;
        point = {
          id: fact.id, a, b, pace: 2.2 + a * 3.4, alpha: 0, flash: arrive ? 1.6 : 0,
          x: cam.x + Math.cos(b * 6.283) * far, y: cam.y + Math.sin(b * 6.283) * far, z: (a - 0.5) * 300, sx: -99, sy: -99,
        };
      }
      point.fact = fact;
      point.thing = things.get(fact.subject_id);
      point.from = Math.min(time(fact.valid_from), now);
      const ended = [fact.valid_to, fact.invalidated_at, fact.expires_at].map(time).filter((at) => at !== null && at <= now);
      point.until = ended.length ? Math.min(...ended) : null;
      return point;
    });
    points.sort((a, b) => b.from - a.from);
    first = points.length ? points[points.length - 1].from : now - DAY_MS;
    // Brightness follows the age of a fact against the age of this memory, so a young one is not all white.
    const fade = Math.max(3 * DAY_MS, Math.min(end - first, 90 * DAY_MS) / 4.5);
    for (const point of points) point.fresh = Math.exp(-(end - point.from) / fade);
    links = graph.links.map((link) => ({ ...link, a: things.get(link.source), b: things.get(link.target) })).filter((link) => link.a && link.b);
    arrange(mode, { keep: arrive });
  }

  function clear() {
    points = [];
    things = new Map();
    links = [];
    groups = [];
    marks = [];
    focus = hover = hoverLink = picked = hits = null;
    day = Infinity;
    setPlaying(false);
    keys.replaceChildren();
    wake();
  }

  const linkFacts = (link) => link.forward + link.backward + (settings.mentions ? link.mentions : 0);
  const shownPoint = (point) => !settings.hidden.includes(point.thing.kind) && (settings.past || point.until === null);

  // ---- Forms -----------------------------------------------------------------------------------

  function readPlaces() {
    try { return JSON.parse(storageGet(localStorage, placesKey) || "{}") || {}; } catch { return {}; }
  }

  // Puts every point in its group and gives it a place there. `keep` leaves the groups that are
  // already on the canvas, and the camera, where they are.
  function arrange(next, { keep } = {}) {
    const before = keep && mode === next ? new Map(groups.map((group) => [group.key, group])) : new Map();
    mode = next;
    marks = [];
    for (const point of points) point.off = !shownPoint(point);
    const shown = points.filter((point) => !point.off);
    for (const thing of things.values()) thing.links.clear();
    for (const link of links) {
      link.weight = linkFacts(link);
      link.on = link.weight >= settings.minFacts && link.weight > 0 && !settings.hidden.includes(link.a.kind) && !settings.hidden.includes(link.b.kind);
      if (!link.on) continue;
      link.a.links.set(link.b.id, link);
      link.b.links.set(link.a.id, link);
    }
    const by = new Map();
    for (const thing of things.values()) {
      if (!settings.hidden.includes(thing.kind)) by.set(thing.id, { key: thing.id, thing, name: thing.name, points: [], x: 0, y: 0, z: 0, r: 0 });
    }
    for (const point of shown) by.get(point.thing.id).points.push(point);
    groups = [...by.values()].filter((group) => group.points.length || group.thing.links.size).sort((a, b) => b.points.length - a.points.length || a.name.localeCompare(b.name));
    for (const group of groups) {
      for (const point of group.points) point.group = group;
    }
    if (mode === "time") river(shown);
    else if (mode === "link") ring();
    else clusters(before);
    // The focused thing is the same thing in every form.
    focus = focus ? groups.find((group) => group.key === focus.key) || null : null;
    hover = hoverLink = null;
    drawKeys();
    if (!keep) (focus && mode === "thing" ? lookAt(focus) : fit());
    wake();
  }

  // The facts of a thing lie loosely around its middle, the newest closest to it. Each has its own share
  // of the room, moved by chance, so they look scattered and still do not lie on each other.
  // `r` is half the width of the cluster and `low` half its height.
  function scatter(group) {
    group.r = group.low = 5;
    group.points.forEach((point, i) => {
      const angle = i * GOLDEN + (point.a - 0.5) * 1.2;
      const out = 6.6 * Math.sqrt(i + 0.4) * (1 + (point.b - 0.5) * 0.4);
      point.ox = Math.cos(angle) * out * 1.2;
      point.oy = Math.sin(angle) * out * 0.85;
      group.r = Math.max(group.r, Math.abs(point.ox) + 5);
      group.low = Math.max(group.low, Math.abs(point.oy) + 5);
    });
  }

  function clusters(before) {
    const places = readPlaces();
    // As wide as the screen: flat on a wide one, tall on a phone.
    const wide = free().w / free().h;
    const stretch = Math.sqrt(Math.max(0.4, Math.min(wide, 1.9)));
    groups.forEach((group, i) => {
      scatter(group);
      // The room it needs, with its name below.
      const [halfWide, halfHigh] = [Math.max(group.r, Math.min(group.name.length, 24) * 4) + 9, group.low + 23];
      const old = before.get(group.key);
      const place = Array.isArray(places[group.key]) && places[group.key].every(Number.isFinite) ? places[group.key] : old && [old.x, old.y, old.z];
      const radius = 85 * Math.sqrt(i);
      Object.assign(group, { halfWide, halfHigh, pinned: Boolean(place) });
      [group.x, group.y, group.z] = place || [Math.cos(i * GOLDEN) * radius * stretch, (Math.sin(i * GOLDEN) * radius) / stretch,(((i * 37) % 19) - 9) * 4];
    });
    // Pushes clusters apart and pulls linked ones together. Those placed by hand do not move.
    const rounds = groups.length > 200 ? 110 : 340;
    const shape = Math.max(0.2, Math.min(wide ** 1.7, 5));
    const across = 0.006 / Math.max(0.3, shape * 0.8);
    const flat = 0.008 * shape;
    for (let round = 0; round < rounds; round++) {
      // The last part only pushes apart, so that no two are left on each other.
      const heat = Math.max(0, 1 - round / (rounds * 0.55));
      for (let i = 0; i < groups.length; i++) {
        const a = groups[i];
        if (!a.pinned) { a.x -= a.x * across * heat; a.y -= a.y * flat * heat; }
        for (let j = 0; j < i; j++) {
          const b = groups[j];
          if (a.pinned && b.pinned) continue;
          let dx = a.x - b.x;
          let dy = a.y - b.y;
          const overX = a.halfWide + b.halfWide - Math.abs(dx);
          const overY = a.halfHigh + b.halfHigh - Math.abs(dy);
          if (overX > 0 && overY > 0) {
            // They cover each other: apart by the shorter way.
            if (overX < overY) { dx = (dx < 0 ? -1 : 1) * overX * 0.4; dy = 0; } else { dy = (dy < 0 ? -1 : 1) * overY * 0.4; dx = 0; }
          } else {
            const pull = -Math.min(a.thing.links.get(b.key)?.weight || 0, 14) * 0.00045 * heat;
            dx *= pull;
            dy *= pull;
          }
          if (!a.pinned) { a.x += b.pinned ? 2 * dx : dx; a.y += b.pinned ? 2 * dy : dy; }
          if (!b.pinned) { b.x -= a.pinned ? 2 * dx : dx; b.y -= a.pinned ? 2 * dy : dy; }
        }
      }
    }
  }

  // Time runs left to right over a fixed width. Facts from long before the rest share one place at
  // the start, so a birthday does not press the last months into one line.
  function river(shown) {
    if (!shown.length) return;
    const times = shown.map((point) => point.from).sort((a, b) => a - b);
    const start = times[Math.floor(times.length * 0.02)];
    const span = Math.max(end - start, 7 * DAY_MS);
    const wide = 1500;
    const slots = 50;
    const at = (when) => ((when - start) / span - 0.5) * wide;
    const counts = new Map();
    const slotOf = (point) => Math.max(-1, Math.floor(((point.from - start) / span) * slots));
    for (const point of shown) counts.set(slotOf(point), (counts.get(slotOf(point)) || 0) + 1);
    for (const point of shown) {
      const slot = slotOf(point);
      const bell = Math.sqrt(-2 * Math.log(point.a + 1e-4)) * Math.cos(6.283 * point.b);
      point.ox = (slot < 0 ? -wide / 2 - 70 : at(point.from)) + (point.b - 0.5) * 24;
      point.oy = bell * (8 + 6 * Math.sqrt(counts.get(slot))) + Math.sin(point.ox / 170) * 60;
      point.oz = Math.cos(point.ox / 130) * 50;
    }
    if (counts.has(-1)) marks.push({ text: "Earlier", x: -wide / 2 - 70 });
    const days = span / DAY_MS;
    const step = [1, 2, 7, 14, 30, 61, 91, 182, 365].find((size) => days / size <= 8) || Math.ceil(days / 8);
    const long = days > 300;
    const label = new Intl.DateTimeFormat(undefined, long ? { month: "short", year: "numeric" } : { day: "numeric", month: "short" });
    for (let when = start; when <= end; when += step * DAY_MS) marks.push({ text: label.format(when), x: at(when) });
  }

  function ring() {
    groups.sort((a, b) => a.thing.kind.localeCompare(b.thing.kind) || b.points.length - a.points.length);
    const share = (group) => 1.5 + group.points.length / 11;
    const all = groups.reduce((sum, group) => sum + share(group), 0);
    let angle = 0;
    for (const group of groups) {
      const wide = (share(group) / all) * Math.PI * 2;
      const row = Math.max(1, Math.floor(share(group) - 0.4));
      group.angle = angle + wide / 2;
      group.wide = wide;
      group.r = 14 + Math.ceil(group.points.length / row) * 9;
      angle += wide;
      group.points.forEach((point, i) => {
        point.turn = row === 1 ? 0 : ((i % row) / (row - 1) - 0.5) * wide * 0.84;
        point.out = 12 + Math.floor(i / row) * 9;
      });
    }
  }

  // ---- Camera ----------------------------------------------------------------------------------

  // How many characters of a name fit beside the ring.
  const ringName = () => (width < 720 ? 11 : 18);
  const free = () => ({ w: Math.max(width - inset.left - inset.right, 160), h: Math.max(height - inset.top - inset.bottom, 120) });

  function centre() {
    to.cx = inset.left + (width - inset.left - inset.right) / 2;
    to.cy = inset.top + (height - inset.top - inset.bottom) / 2;
  }

  function fit() {
    centre();
    const room = free();
    Object.assign(to, { x: 0, y: 0, z: 0, yaw: 0, pitch: mode === "thing" ? 0.18 : 0 });
    if (mode === "link") {
      const out = RING + Math.max(40, ...groups.map((group) => group.r));
      // Room for the names around it, which do not grow with the ring.
      const name = ringName() * 6.4 + 16;
      to.s = Math.max(0.2, Math.min(room.w - 2 * name, room.h - 2 * name + 20) / (2 * out));
    } else {
      let [x0, x1, y0, y1] = [Infinity, -Infinity, Infinity, -Infinity];
      const cover = (x, y, r) => { x0 = Math.min(x0, x - r); x1 = Math.max(x1, x + r); y0 = Math.min(y0, y - r); y1 = Math.max(y1, y + r); };
      if (mode === "time") { for (const point of points) if (!point.off) cover(point.ox, point.oy, 6); } else for (const group of groups) { cover(group.x - group.halfWide, group.y - group.halfHigh, 0); cover(group.x + group.halfWide, group.y + group.halfHigh, 0); }
      if (x0 === Infinity) { to.s = 1; return; }
      to.x = (x0 + x1) / 2;
      to.y = (y0 + y1) / 2;
      // The sides come nearer while the sky sways, so they keep a tenth free.
      to.s = Math.min((room.w * 0.9 - 20) / Math.max(x1 - x0, 1),(room.h - 40) / Math.max(y1 - y0, 1), 2.2);
    }
    wake();
  }

  function lookAt(group) {
    centre();
    const room = free();
    Object.assign(to, { x: group.x, y: group.y, z: group.z, s: Math.min(2.6, Math.max(1.2, Math.min(room.w, room.h) / (group.r * 4.6))) });
    wake();
  }

  function zoom(factor, x = to.cx, y = to.cy) {
    const next = Math.max(0.12, Math.min(9, to.s * factor));
    if (mode !== "thing" || !focus) {
      const slip = 1 / to.s - 1 / next;
      to.x += (x - to.cx) * slip * Math.cos(to.yaw);
      to.y += (y - to.cy) * slip;
    }
    to.s = next;
    wake();
  }

  let cosYaw = 1;
  let sinYaw = 0;
  let cosPitch = 1;
  let sinPitch = 0;
  function project(x, y, z) {
    x -= cam.x; y -= cam.y; z -= cam.z;
    const right = x * cosYaw + z * sinYaw;
    const deep = -x * sinYaw + z * cosYaw;
    const down = y * cosPitch - deep * sinPitch;
    const away = y * sinPitch + deep * cosPitch;
    const scale = (cam.s * EYE) / (EYE + Math.max(away, -900));
    return [cam.cx + right * scale, cam.cy + down * scale, scale];
  }

  // ---- Colors ----------------------------------------------------------------------------------

  // One look for both pages: clear colors on white or black, from sky blue for an old fact over blue and
  // violet to pink for the newest.
  // The light page is the dark one turned over, so only these values differ and never how it is drawn.
  const LOOKS = {
    dark: {
      page: "#000000", text: "#f5f5f7", quiet: "#a1a1a6", veil: "rgba(0, 0, 0, 0.85)", line: "#7d8cff",
      ages: [[64, 176, 255], [41, 128, 255], [125, 100, 255], [205, 90, 250], [255, 85, 165]], ended: [70, 72, 84],
    },
    light: {
      page: "#ffffff", text: "#1d1d1f", quiet: "#6e6e73", veil: "rgba(255, 255, 255, 0.92)", line: "#8a96f0",
      ages: [[74, 186, 255], [0, 122, 255], [98, 84, 245], [185, 70, 235], [255, 60, 145]], ended: [212, 214, 222],
    },
  };
  const DOT = [[0, 1], [0.31, 1], [0.37, 0], [1, 0]]; // Crisp, for the gray points: a soft gray edge reads as dirt.
  const LIT = (glow) => [[0, 1], [0.31, 1], [0.36, glow], [0.5, glow * 0.4], [0.72, 0], [1, 0]]; // The same point with a little light around it. It stays narrow, since the light of close points adds up.
  const GLOW = [[0, 1], [0.16, 0.95], [0.26, 0.32], [0.55, 0.08], [1, 0]];
  const mix = (from, into, share) => from.map((value, k) => value + (into[k] - value) * share);

  let color = LOOKS.dark;
  let dots = [];
  let endedDot = null;
  let newDot = null;

  function dot(rgb, stops) {
    const sprite = document.createElement("canvas");
    sprite.width = sprite.height = 64;
    const paint = sprite.getContext("2d");
    const fill = paint.createRadialGradient(32, 32, 0, 32, 32, 32);
    for (const [at, alpha] of stops) fill.addColorStop(at, `rgba(${rgb.map(Math.round)}, ${alpha})`);
    paint.fillStyle = fill;
    paint.fillRect(0, 0, 64, 64);
    return sprite;
  }

  function setTheme(isDark) {
    color = { ...LOOKS[isDark ? "dark" : "light"], font: getComputedStyle(document.documentElement).getPropertyValue("--ds-font").trim() || "system-ui" };
    const steps = color.ages.length - 1;
    dots = Array.from({ length: 24 }, (_, i) => {
      const at = Math.min((i / 23) * steps, steps - 0.001);
      return dot(mix(color.ages[Math.floor(at)], color.ages[Math.floor(at) + 1], at % 1), LIT(isDark ? 0.15 : 0.12));
    });
    endedDot = dot(color.ended, DOT);
    newDot = dot(color.ages[steps], GLOW);
    wake();
  }

  // ---- Drawing ---------------------------------------------------------------------------------

  // Starts the loop again. Without use or movement for a minute it stops, so an open page costs nothing.
  function wake() {
    touched = performance.now();
    if (!raf && width) {
      last = 0;
      raf = requestAnimationFrame(frame);
    }
  }

  const living = () => settings.motion && !calm.matches;

  function frame(now) {
    raf = 0;
    const dt = last ? Math.min((now - last) / 1000, 0.05) : 0.016;
    last = now;
    frames++;
    const resting = !living() || now - touched > REST_AFTER_MS;
    drift += ((resting ? 0 : 1) - drift) * (1 - Math.exp(-dt * 2));
    if (!held) {
      spin += dt * 0.16 * drift;
      if (!focus && !hover && !hits) {
        // It sways and does not go round: from the side the clusters would cover each other.
        if (mode === "thing") to.yaw += Math.cos(spin / 2) * dt * 0.005 * drift;
        if (mode === "link") turn += dt * 0.012 * drift;
      }
    }
    let moved = 0;
    const jump = calm.matches ? 1 : 1 - Math.exp(-dt * 4.2);
    for (const key of Object.keys(cam)) {
      const step = (to[key] - cam[key]) * jump;
      cam[key] += step;
      moved = Math.max(moved, Math.abs(step) * (key === "s" || key === "yaw" || key === "pitch" ? 300 : 1));
    }
    cosYaw = Math.cos(cam.yaw); sinYaw = Math.sin(cam.yaw); cosPitch = Math.cos(cam.pitch); sinPitch = Math.sin(cam.pitch);
    if (playing) {
      day += (dt * (end - first)) / 12;
      if (day >= end) { day = Infinity; setPlaying(false); }
      tellDay();
      moved = 1;
    }
    moved = Math.max(moved, draw(now, dt));
    // The end of playing has already asked for a frame. A second one would start a second loop.
    if (!raf && (playing || held || moved > 0.02 || drift > 0.01)) raf = requestAnimationFrame(frame);
  }

  function draw(now, dt) {
    ctx.globalAlpha = 1;
    ctx.fillStyle = color.page;
    ctx.fillRect(0, 0, width, height);
    if (mode === "link") {
      for (const group of groups) { group.x = Math.cos(group.angle + turn) * RING; group.y = Math.sin(group.angle + turn) * RING; group.z = 0; }
    }
    if (mode !== "time") for (const group of groups) [group.sx, group.sy, group.scale] = project(group.x, group.y, group.z);
    const lit = focus || hover;
    const near = focus ? new Set([focus.key, ...focus.thing.links.keys()]) : null;
    drawLines(now, lit);
    const moved = drawPoints(now, dt, near);
    drawNames(near);
    return moved;
  }

  function drawLines(now, lit) {
    drawnLinks = [];
    if (mode === "time") return;
    const at = new Map(groups.map((group) => [group.key, group]));
    const [ox, oy] = project(0, 0, 0);
    ctx.strokeStyle = color.line;
    for (const link of links) {
      if (!link.on) continue;
      const a = at.get(link.a.id);
      const b = at.get(link.b.id);
      if (!a || !b) continue;
      const mine = lit ? a === lit || b === lit : link === hoverLink;
      const strong = link.weight >= Math.min(4, 1 + groups.length / 20);
      if (!mine && (focus || hits || !strong)) continue;
      const mx = mode === "link" ? ox + (a.sx + b.sx - 2 * ox) * 0.12 : (a.sx + b.sx) / 2 + (b.sy - a.sy) * 0.16;
      const my = mode === "link" ? oy + (a.sy + b.sy - 2 * oy) * 0.12 : (a.sy + b.sy) / 2 - (b.sx - a.sx) * 0.16;
      // By thing a line stops at the cluster and does not run through it.
      const edge = (group) => {
        const part = mode === "thing" ? Math.min(((group.r + 3) * group.scale) / Math.abs(mx - group.sx || 1), ((group.low + 3) * group.scale) / Math.abs(my - group.sy || 1), 1) : 0;
        return [group.sx + (mx - group.sx) * part, group.sy + (my - group.sy) * part];
      };
      const [ax, ay] = edge(a);
      const [bx, by] = edge(b);
      drawnLinks.push({ link, ax, ay, bx, by, mx, my });
      ctx.globalAlpha = (link === hoverLink ? 0.9 : mine ? Math.min(0.16 + link.weight / 45, 0.62) : Math.min(0.07 + link.weight / 170, 0.26)) * (day === Infinity ? 1 : 0.35);
      ctx.lineWidth = link === hoverLink ? 3 : mine ? Math.min(0.8 + link.weight / 16, 2.6) : 1;
      ctx.beginPath();
      ctx.moveTo(ax, ay);
      ctx.quadraticCurveTo(mx, my, bx, by);
      ctx.stroke();
      if (drift > 0.05 && (mine || link.weight > 9)) {
        const seed = parseInt(link.a.id.slice(-4), 16) + parseInt(link.b.id.slice(-4), 16);
        const u = (now / (mine ? 2600 : 6200) + (seed % 97) / 97) % 1;
        const v = 1 - u;
        const size = mine ? 17 : 10;
        ctx.globalAlpha = Math.sin(u * Math.PI) * 0.9 * drift;
        ctx.drawImage(dots[10], v * v * ax + 2 * u * v * mx + u * u * bx - size / 2, v * v * ay + 2 * u * v * my + u * u * by - size / 2, size, size);
      }
    }
  }

  function drawPoints(now, dt, near) {
    let moved = 0;
    for (const point of points) {
      const { group } = point;
      const rank = hits ? hits.get(point.id) : undefined;
      let [x, y, z] = [point.x, point.y, point.z];
      if (rank !== undefined) {
        const angle = rank * GOLDEN + spin * 0.6;
        const out = (16 + 30 * Math.sqrt(rank)) / Math.max(to.s, 0.4);
        x = to.x + Math.cos(angle) * out; y = to.y + Math.sin(angle) * out * 0.8; z = to.z - 60;
      } else if (!point.off && mode === "link") {
        const angle = group.angle + turn + point.turn;
        const out = RING + point.out + Math.sin(now / 900 + point.out / 14 + group.angle * 3) * 1.6 * drift;
        x = Math.cos(angle) * out; y = Math.sin(angle) * out; z = 0;
      } else if (!point.off && mode === "time") {
        x = point.ox; y = point.oy + Math.sin(now / 1700 + point.ox / 90) * 5 * drift; z = point.oz;
      } else if (!point.off) {
        // A cluster always faces the reader, however the sky is turned. Every point floats on its own.
        const right = point.ox + Math.sin(now / (1500 + point.b * 1300) + point.a * 6.283) * 2.2 * drift;
        const down = point.oy + Math.cos(now / (1500 + point.a * 1300) + point.b * 6.283) * 2.2 * drift;
        x = group.x + right * cosYaw + down * sinPitch * sinYaw;
        y = group.y + down * cosPitch;
        z = group.z + right * sinYaw - down * sinPitch * cosYaw;
      }
      const pace = calm.matches ? 1 : 1 - Math.exp(-dt * point.pace);
      const [dx, dy, dz] = [(x - point.x) * pace, (y - point.y) * pace, (z - point.z) * pace];
      point.x += dx; point.y += dy; point.z += dz;
      moved = Math.max(moved, (Math.abs(dx) + Math.abs(dy) + Math.abs(dz)) * cam.s);

      const born = point.from <= day;
      const ended = point.until !== null && point.until <= Math.min(day, end);
      let want = ended ? 0.45 : 1;
      if (!born || point.off) want = 0;
      else if (hits) want = rank === undefined ? 0.09 : 1;
      else if (near && mode !== "time") want *= group === focus ? 1 : near.has(group.key) ? 0.55 : 0.12;
      else if (focus) want *= group === focus ? 1 : 0.18;
      if (born && point.born === false && playing) point.flash = 1;
      point.born = born;
      const fade = (want - point.alpha) * (1 - Math.exp(-dt * 6));
      point.alpha += fade;
      point.flash *= Math.exp(-dt * 1.9);
      moved = Math.max(moved, Math.abs(fade) * 4, point.flash > 0.03 ? 1 : 0);
      if (point.alpha < 0.01) { point.sx = point.sy = -999; continue; }

      const [sx, sy, scale] = project(point.x, point.y, point.z);
      point.sx = sx; point.sy = sy;
      const size = (ended ? 12 : 14 + point.fresh * 9) * Math.min(Math.pow(scale, 0.72), 3.2) * settings.pointSize * 1.35 * (rank !== undefined ? 1.35 : 1) * (point.id === picked ? 1.9 : 1);
      ctx.globalAlpha = point.id === picked ? 1 : point.alpha;
      ctx.drawImage(ended ? endedDot : dots[Math.round(Math.sqrt(point.fresh) * 23)], sx - size / 2, sy - size / 2, size, size);
      if (point.flash > 0.03) {
        const glow = size * (1 + point.flash * 1.9);
        ctx.globalAlpha = Math.min(point.flash, 1) * 0.75;
        ctx.drawImage(newDot, sx - glow / 2, sy - glow / 2, glow, glow);
      }
    }
    return moved;
  }

  function drawNames(near) {
    ctx.lineJoin = "round";
    ctx.lineWidth = 4;
    ctx.strokeStyle = color.veil;
    const write = (text, x, y) => { ctx.strokeText(text, x, y); ctx.fillText(text, x, y); };
    if (mode === "time") {
      ctx.textAlign = "center";
      ctx.font = `500 13px ${color.font}`;
      ctx.fillStyle = color.quiet;
      ctx.globalAlpha = 1;
      let free = -Infinity;
      for (const mark of marks) {
        const [x] = project(mark.x, 0, 0);
        const half = ctx.measureText(mark.text).width / 2;
        if (x - half < free || x < half || x > width - half) continue;
        free = x + half + 14;
        write(mark.text, x, height - inset.bottom - 8);
      }
      return;
    }
    if (hits) return;
    if (mode === "link") {
      for (const group of groups) {
        const lit = group === focus || group === hover;
        if (!lit && (group.wide * (RING + group.r) * group.scale * settings.labels < 10.5 || (near && !near.has(group.key)))) continue;
        const angle = group.angle + turn;
        const [x, y] = project(Math.cos(angle) * (RING + group.r + 8), Math.sin(angle) * (RING + group.r + 8), 0);
        const left = Math.cos(angle) < 0;
        const big = group.points.length > 40;
        ctx.save();
        ctx.translate(x, y);
        ctx.rotate(left ? angle + Math.PI : angle);
        ctx.textAlign = left ? "right" : "left";
        ctx.font = `${lit || big ? 600 : 500} ${lit ? 15 : big ? 14 : 11.5}px ${color.font}`;
        ctx.globalAlpha = lit ? 1 : 0.86;
        ctx.fillStyle = color.text;
        write(lit ? group.name : shorten(group.name, ringName()), 0, 4);
        ctx.restore();
      }
      return;
    }
    // By thing: the lit cluster first, then the big ones. A name that would cover
    // another name or cluster is made shorter or left out.
    ctx.textAlign = "center";
    const order = [...groups].sort((a, b) => (b === focus) + (b === hover) - (a === focus) - (a === hover) || b.points.length - a.points.length);
    const taken = [];
    const bodies = groups.filter((group) => group.points.length > 3).map((group) => {
      const half = group.r * group.scale;
      const low = group.low * group.scale;
      return { group, box: [group.sx - half, group.sy - low, group.sx + half, group.sy + low] };
    });
    for (const group of order) {
      const lit = group === focus || group === hover;
      if (near && !near.has(group.key) && !lit) continue;
      const measure = (text) => {
        if (group.nameKey !== ctx.font + text) { group.nameKey = ctx.font + text; group.nameWidth = ctx.measureText(text).width; }
        return group.nameWidth;
      };
      const size = lit ? 16 : Math.min(12 + Math.sqrt(group.points.length) * 0.28, 16);
      ctx.font = `${lit || group.points.length > 40 ? 600 : 500} ${size}px ${color.font}`;
      const y = group.sy + group.low * group.scale + size;
      group.nameY = y - size * 0.35;
      const boxOf = (text) => {
        measure(text);
        const half = group.nameWidth / 2 + 5 / settings.labels;
        return [group.sx - half, y - size, group.sx + half, y + 6];
      };
      const meets = (box, other) => box[0] < other[2] && box[2] > other[0] && box[1] < other[3] && box[3] > other[1];
      const covers = (box) => bodies.some((other) => other.group !== group && meets(box, other.box));
      let text = lit ? group.name : shorten(group.name, 24);
      let box = boxOf(text);
      if (!lit && covers(box)) box = boxOf((text = shorten(group.name, 14)));
      group.named = lit || !(taken.some((other) => meets(box, other)) || (group.points.length <= 40 && covers(box)));
      if (!group.named) continue;
      taken.push(box);
      ctx.globalAlpha = lit ? 1 : Math.min(0.66 + group.points.length / 120, 1);
      ctx.fillStyle = color.text;
      write(text, group.sx, y);
    }
    ctx.globalAlpha = 1;
  }

  // ---- Pointer and keyboard --------------------------------------------------------------------

  function pointAt(x, y) {
    let best = null;
    let nearest = 11;
    for (const point of points) {
      if (point.alpha < 0.2) continue;
      const distance = Math.hypot(point.sx - x, point.sy - y);
      if (distance < nearest) { nearest = distance; best = point; }
    }
    return best;
  }

  function groupAt(x, y) {
    if (mode === "time" || hits) return null;
    if (mode === "link") return pointAt(x, y)?.group || null;
    let best = null;
    let nearest = Infinity;
    for (const group of groups) {
      const distance = Math.hypot(group.sx - x, group.sy - y);
      const onName = Math.abs(group.sx - x) < (group.nameWidth || 60) / 2 && group.named && Math.abs(y - group.nameY) < 11;
      const onPoints = Math.abs(group.sx - x) < group.r * group.scale + 6 && Math.abs(group.sy - y) < group.low * group.scale + 6;
      if ((onPoints || onName) && distance < nearest) { nearest = distance; best = group; }
    }
    return best;
  }

  function linkAt(x, y) {
    let best = null;
    let nearest = 6;
    for (const { link, ax, ay, bx, by, mx, my } of drawnLinks) {
      for (let i = 1; i < 24; i++) {
        const u = i / 24;
        const v = 1 - u;
        const distance = Math.hypot(v * v * ax + 2 * u * v * mx + u * u * bx - x, v * v * ay + 2 * u * v * my + u * u * by - y);
        if (distance < nearest) { nearest = distance; best = link; }
      }
    }
    return best;
  }

  const hideTip = () => { tip.hidden = true; };
  function showTip(x, y, text, note) {
    tip.replaceChildren(text, h("small", {}, note));
    tip.hidden = false;
    const box = tip.getBoundingClientRect();
    tip.style.left = `${Math.max(12, Math.min(x + 16, width - box.width - 12))}px`;
    tip.style.top = `${Math.max(12, y + 16 + box.height > height - 12 ? y - box.height - 12 : y + 16)}px`;
  }

  function look(x, y) {
    const point = pointAt(x, y);
    hover = groupAt(x, y);
    hoverLink = point || hover ? null : linkAt(x, y);
    picked = point?.id || null;
    canvas.classList.toggle("pointing", Boolean(point || hover || hoverLink));
    if (point) showTip(x, y, shorten(point.fact.statement, 200), `${point.thing.name}, ${point.until === null ? `since ${date(point.fact.valid_from)}` : `${date(point.fact.valid_from)} to ${date(new Date(point.until).toISOString())}`}`);
    else if (hoverLink) showTip(x, y, `${hoverLink.a.name} and ${hoverLink.b.name}`, `${factCount(hoverLink.weight)} connect them`);
    else hideTip();
    wake();
  }

  let held = null;
  const fingers = new Map();
  canvas.addEventListener("pointerdown", (event) => {
    canvas.setPointerCapture(event.pointerId);
    fingers.set(event.pointerId, [event.clientX, event.clientY]);
    hideTip();
    if (fingers.size > 1) { held = { pinch: spanOf(), far: 99 }; return; }
    held = { x: event.clientX, y: event.clientY, group: groupAt(event.clientX, event.clientY), point: pointAt(event.clientX, event.clientY), far: 0 };
    held.link = held.group || held.point ? null : linkAt(event.clientX, event.clientY);
    canvas.classList.add("held");
    wake();
  });
  const spanOf = () => { const [a, b] = [...fingers.values()]; return Math.hypot(a[0] - b[0], a[1] - b[1]) || 1; };
  canvas.addEventListener("pointermove", (event) => {
    const { clientX: x, clientY: y } = event;
    if (!held) { if (event.pointerType !== "touch") look(x, y); return; }
    if (fingers.has(event.pointerId)) fingers.set(event.pointerId, [x, y]);
    if (held.pinch) {
      if (fingers.size < 2) return;
      const span = spanOf();
      zoom(span / held.pinch);
      held.pinch = span;
      return;
    }
    const dx = x - held.x;
    const dy = y - held.y;
    held.far += Math.hypot(dx, dy);
    held.x = x; held.y = y;
    if (held.far < 5) return;
    wake();
    if (held.group && mode === "thing") {
      held.group.x += (dx / held.group.scale) * cosYaw;
      held.group.z += (dx / held.group.scale) * sinYaw;
      held.group.y += dy / held.group.scale;
    } else if (mode !== "thing" || event.shiftKey) {
      to.x -= dx / cam.s; to.y -= dy / cam.s;
      cam.x = to.x; cam.y = to.y;
    } else {
      to.yaw += dx * 0.005;
      to.pitch = Math.max(-1.2, Math.min(1.2, to.pitch + dy * 0.004));
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    const was = held;
    fingers.delete(event.pointerId);
    if (fingers.size) return;
    held = null;
    canvas.classList.remove("held");
    if (!was || was.pinch) return;
    if (was.far >= 5) {
      if (was.group && mode === "thing") {
        const { key, x, y, z } = was.group;
        was.group.pinned = true;
        storageSet(localStorage, placesKey, JSON.stringify({ ...readPlaces(), [key]: [x, y, z].map(Math.round) }));
      }
      return;
    }
    // A point is a fact of its own once its cluster is open, in time, and among answers.
    if (was.point && (mode === "time" || hits || was.group === focus)) on.fact(was.point.id);
    else if (was.group) on.thing(was.group.key);
    else if (was.link) on.link(was.link);
    else if (focus) setFocus(null);
    wake();
  });
  canvas.addEventListener("pointercancel", (event) => { fingers.delete(event.pointerId); held = null; canvas.classList.remove("held"); });
  canvas.addEventListener("pointerleave", () => { if (!held) { hover = hoverLink = picked = null; hideTip(); } });
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
    const delta = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY;
    zoom(Math.exp(-Math.max(-120, Math.min(120, delta)) * 0.0022), event.clientX, event.clientY);
  }, { passive: false });

  // A canvas is one picture to a screen reader. These buttons, hidden until focused, name each thing
  // and open it.
  function drawKeys() {
    const active = document.activeElement?.parentElement === keys ? document.activeElement.dataset.key : null;
    keys.replaceChildren(...[...groups].sort((a, b) => b.points.length - a.points.length).map((group) => h("button", {
      "data-key": group.key, "aria-label": `${group.name}, ${factCount(group.points.length)}`,
      onfocus: () => { hover = group; wake(); }, onblur: () => { hover = null; wake(); }, onclick: () => on.thing(group.key),
    }, group.name)));
    if (active) [...keys.children].find((button) => button.dataset.key === active)?.focus();
  }

  // ---- What app.js uses ------------------------------------------------------------------------

  function setFocus(id) {
    const next = id ? groups.find((group) => group.key === id) || null : null;
    if (!next && !focus) return;
    focus = next;
    if (focus && mode === "thing") lookAt(focus); else fit();
    wake();
  }

  function setHits(ids) {
    hits = ids ? new Map(ids.map((id, rank) => [id, rank])) : null;
    if (hits) { focus = null; fit(); }
    wake();
  }

  // The part of the page that windows and the dock leave free.
  function setInset(next) {
    if (Object.keys(next).every((key) => inset[key] === next[key])) return;
    inset = next;
    if (focus && mode === "thing") lookAt(focus); else fit();
  }

  const tellDay = () => on.day(day === Infinity ? 1 : (day - first) / Math.max(end - first, 1), day === Infinity ? "Today" : date(new Date(day).toISOString()));
  function setPlaying(running) {
    if (playing === running) return;
    playing = running;
    on.play(running);
    wake();
  }
  function play() {
    if (playing) { setPlaying(false); return; }
    if (day === Infinity) day = first - 1;
    setPlaying(true);
  }
  function setDay(share) {
    setPlaying(false);
    day = share >= 1 ? Infinity : first + share * (end - first);
    tellDay();
    wake();
  }

  function reset() {
    try { localStorage.removeItem(placesKey); } catch { /* nothing was kept */ }
    focus = hits = null;
    setDay(1);
    arrange(mode);
  }

  new ResizeObserver(() => {
    const ratio = Math.min(devicePixelRatio || 1, 2);
    width = canvas.clientWidth;
    height = canvas.clientHeight;
    if (!width || !height) return;
    canvas.width = Math.round(width * ratio);
    canvas.height = Math.round(height * ratio);
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    if (focus && mode === "thing") lookAt(focus); else fit();
  }).observe(canvas);
  addEventListener("keydown", wake);

  return {
    setData, clear, setTheme, setFocus, setHits, setInset, setDay, play, reset, zoom, wake,
    arrange: (next) => arrange(next),
    refilter: () => arrange(mode),
    // Marks one fact while its row is pointed at.
    pick: (id) => { picked = id; wake(); },
    mode: () => mode,
    things: () => [...things.values()],
    thing: (id) => things.get(id) || null,
    // For checks in a browser: what is drawn where.
    look: () => ({ points: points.length, shown: points.filter((point) => point.alpha > 0.05).length, frames, running: raf !== 0, focus: focus?.key || null, groups: groups.map(({ key, name, sx, sy }) => ({ key, name, sx, sy })) }),
  };
}
