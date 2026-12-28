//! The Map view: the people and things in the facts known now, joined by the facts that link them.
//! The server builds the graph, as for the web page's map. Here it is laid out and drawn on a
//! braille canvas. Keys hop from node to node instead of a mouse clicking one.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as Stroke};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Wrap};
use ratatui::Frame;
use uuid::Uuid;

use super::app::{clean, fit, humanize, ACCENT, MUTED};

/// Columns kept free right of the rightmost node, so its name fits when the map is fitted.
const LABEL_ROOM: f64 = 20.0;
const NAME_WIDTH: usize = 24;
const MAX_ZOOM: f64 = 20.0;
const KIND_COLORS: [Color; 6] = [
    Color::Blue,
    Color::Magenta,
    Color::Green,
    Color::Yellow,
    Color::LightRed,
    Color::LightCyan,
];
const EDGE: Color = Color::Indexed(240);

/// A person or thing named in a fact.
pub struct Node {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    x: f64,
    y: f64,
    /// How many other nodes it is linked to.
    pub degree: usize,
    /// How many facts are about it, point at it or mention it.
    pub facts: i64,
}

/// All facts between two nodes.
struct Edge {
    from: usize,
    to: usize,
    facts: i64,
    /// What a fact states about the two. `None` when facts only mention one beside the other.
    predicate: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// What is written on the canvas.
struct Labels {
    /// Nodes whose name shows.
    named: HashSet<usize>,
    /// The words of the selected node's links, each at a world point.
    predicates: Vec<(f64, f64, String)>,
}

fn label(node: &Node) -> String {
    format!(" {}", fit(&clean(&node.name), NAME_WIDTH))
}

pub struct Graph {
    pub nodes: Vec<Node>,
    edges: Vec<Edge>,
    kinds: Vec<String>,
    /// Nodes the server left out because of its cap.
    left_out: i64,
    selected: usize,
    /// 1 shows the whole map.
    zoom: f64,
    /// The world point at the middle of the canvas, or `None` for the middle of the whole map.
    center: Option<(f64, f64)>,
    /// The canvas size at the last draw, so a key can tell whether a node is on screen.
    canvas: Cell<(u16, u16)>,
}

impl Graph {
    pub fn new(graph: memoryos_core::Graph) -> Self {
        let left_out = graph.total_nodes - graph.nodes.len() as i64;
        let mut nodes: Vec<Node> = graph
            .nodes
            .into_iter()
            .map(|node| Node {
                id: node.id,
                name: node.name,
                kind: node.kind,
                x: 0.0,
                y: 0.0,
                degree: 0,
                facts: node.facts,
            })
            .collect();
        let index: HashMap<Uuid, usize> = nodes
            .iter()
            .enumerate()
            .map(|(at, node)| (node.id, at))
            .collect();
        let mut edges = Vec::new();
        for link in graph.links {
            let (Some(&from), Some(&to)) = (index.get(&link.source), index.get(&link.target))
            else {
                continue;
            };
            nodes[from].degree += 1;
            nodes[to].degree += 1;
            edges.push(Edge {
                from,
                to,
                facts: link.forward + link.backward + link.mentions,
                predicate: link.predicate,
            });
        }
        layout(&mut nodes, &edges);
        let mut kinds: Vec<String> = Vec::new();
        for node in &nodes {
            if !kinds.contains(&node.kind) {
                kinds.push(node.kind.clone());
            }
        }
        // The most linked node first, so the map opens on its middle.
        let selected = nodes
            .iter()
            .enumerate()
            .max_by_key(|(at, node)| (node.degree, std::cmp::Reverse(*at)))
            .map_or(0, |(at, _)| at);
        Self {
            nodes,
            edges,
            kinds,
            left_out,
            selected,
            zoom: 1.0,
            center: None,
            canvas: Cell::new((0, 0)),
        }
    }

    pub fn selected(&self) -> Option<&Node> {
        self.nodes.get(self.selected)
    }

    /// Selects the node with this id when it is still on the map, after a reload.
    pub fn keep_selection(&mut self, id: Uuid) {
        if let Some(at) = self.nodes.iter().position(|node| node.id == id) {
            self.selected = at;
        }
    }

    /// Moves the selection to the nearest node in `direction`, favoring nodes straight ahead.
    pub fn hop(&mut self, direction: Direction) {
        let Some(from) = self.selected() else {
            return;
        };
        let (dx, dy) = match direction {
            Direction::Left => (-1.0, 0.0),
            Direction::Right => (1.0, 0.0),
            Direction::Up => (0.0, 1.0),
            Direction::Down => (0.0, -1.0),
        };
        let best = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(at, _)| *at != self.selected)
            .filter_map(|(at, node)| {
                let (x, y) = (node.x - from.x, node.y - from.y);
                let along = x * dx + y * dy;
                (along > 0.0).then(|| (at, along + 2.0 * (x * dy - y * dx).abs()))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(at, _)| at);
        if let Some(at) = best {
            self.select(at);
        }
    }

    /// Selects the most linked node whose name contains `text`. False when none does.
    pub fn find(&mut self, text: &str) -> bool {
        let needle = text.trim().to_lowercase();
        if needle.is_empty() {
            return false;
        }
        let found = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.name.to_lowercase().contains(&needle))
            .max_by_key(|(at, node)| (node.degree, std::cmp::Reverse(*at)))
            .map(|(at, _)| at);
        found.inspect(|at| self.select(*at)).is_some()
    }

    /// Zooms in on the selected node.
    pub fn zoom_in(&mut self) {
        self.zoom = (self.zoom * 1.5).min(MAX_ZOOM);
        self.center = self.selected().map(|node| (node.x, node.y));
    }

    pub fn zoom_out(&mut self) {
        self.zoom /= 1.5;
        if self.zoom <= 1.0 {
            self.fit();
        }
    }

    pub fn fit(&mut self) {
        self.zoom = 1.0;
        self.center = None;
    }

    fn select(&mut self, at: usize) {
        self.selected = at;
        let (width, height) = self.canvas.get();
        let node = &self.nodes[at];
        if width == 0 || height == 0 {
            return;
        }
        let (x, y) = self.bounds(width, height);
        let inside = node.x >= x[0] && node.x <= x[1] && node.y >= y[0] && node.y <= y[1];
        if !inside {
            self.center = Some((node.x, node.y));
        }
    }

    /// The world rectangle a canvas of `width` by `height` cells shows. A cell is about twice as
    /// tall as it is wide, so it covers twice the world height, which keeps the map's shape.
    fn bounds(&self, width: u16, height: u16) -> ([f64; 2], [f64; 2]) {
        let (width, height) = (f64::from(width), f64::from(height));
        let fold = |(low, high): (f64, f64), value: f64| (low.min(value), high.max(value));
        let empty = (f64::INFINITY, f64::NEG_INFINITY);
        let (min_x, max_x) = self.nodes.iter().map(|node| node.x).fold(empty, fold);
        let (min_y, max_y) = self.nodes.iter().map(|node| node.y).fold(empty, fold);
        let (min_x, max_x, min_y, max_y) = if self.nodes.is_empty() {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (min_x, max_x, min_y, max_y)
        };
        let whole = ((max_x - min_x).max(1.0) / (width - LABEL_ROOM - 2.0).max(4.0))
            .max((max_y - min_y).max(1.0) / ((height - 1.0) * 2.0).max(2.0));
        let scale = whole / self.zoom;
        let (cx, cy) = self.center.unwrap_or((
            (min_x + max_x) / 2.0 + LABEL_ROOM / 2.0 * whole,
            (min_y + max_y) / 2.0,
        ));
        (
            [cx - width / 2.0 * scale, cx + width / 2.0 * scale],
            [cy - height * scale, cy + height * scale],
        )
    }

    /// The selected node and the nodes one link away from it.
    fn near(&self) -> HashSet<usize> {
        let mut near = HashSet::from([self.selected]);
        for edge in &self.edges {
            if edge.from == self.selected {
                near.insert(edge.to);
            }
            if edge.to == self.selected {
                near.insert(edge.from);
            }
        }
        near
    }

    fn color(&self, node: &Node) -> Color {
        let at = self.kinds.iter().position(|kind| *kind == node.kind);
        KIND_COLORS[at.unwrap_or(0) % KIND_COLORS.len()]
    }

    /// Which names fit on a canvas of `width` by `height` cells without covering a node or another
    /// name. The selected node's always shows, then its neighbors and the best linked nodes go first.
    /// Zooming in makes room for the rest.
    fn labels(&self, near: &HashSet<usize>, width: u16, height: u16) -> Labels {
        let (x_bounds, y_bounds) = self.bounds(width, height);
        let cell = |x: f64, y: f64| {
            let across = (x - x_bounds[0]) / (x_bounds[1] - x_bounds[0]);
            let down = (y_bounds[1] - y) / (y_bounds[1] - y_bounds[0]);
            (
                (across * f64::from(width.saturating_sub(1))) as i64,
                (down * f64::from(height.saturating_sub(1))) as i64,
            )
        };
        let mut taken: HashSet<(i64, i64)> =
            self.nodes.iter().map(|node| cell(node.x, node.y)).collect();
        let mut place = |(column, row): (i64, i64), text: &str, always: bool| {
            // One more cell, so two names never touch.
            let length = Span::raw(text).width() as i64;
            let cells = (0..=length).map(|at| (column + at, row));
            let fits = column + length <= i64::from(width);
            let free = always || (fits && cells.clone().all(|cell| !taken.contains(&cell)));
            if free {
                taken.extend(cells);
            }
            free
        };
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by_key(|at| {
            let rank = (
                *at == self.selected,
                near.contains(at),
                self.nodes[*at].degree,
            );
            std::cmp::Reverse(rank)
        });
        let named = order
            .into_iter()
            .filter(|at| {
                let node = &self.nodes[*at];
                let (column, row) = cell(node.x, node.y);
                place((column + 1, row), &label(node), *at == self.selected)
            })
            .collect();
        let predicates = self
            .edges
            .iter()
            .filter(|edge| edge.from == self.selected || edge.to == self.selected)
            .filter_map(|edge| {
                let text = fit(&humanize(edge.predicate.as_deref()?), 18);
                let (from, to) = (&self.nodes[edge.from], &self.nodes[edge.to]);
                let (x, y) = ((from.x + to.x) / 2.0, (from.y + to.y) / 2.0);
                place(cell(x, y), &text, false).then_some((x, y, text))
            })
            .collect();
        Labels { named, predicates }
    }

    /// The map, with the selected node's card beside it when `side` is true.
    pub fn draw(&self, frame: &mut Frame, area: Rect, scope: Line<'static>, side: bool) {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(MUTED))
            .title(Span::styled(
                format!(" Map · {} people and things ", self.nodes.len()),
                Style::new().bold(),
            ))
            .title_top(scope)
            .title_bottom(self.legend());
        if self.nodes.is_empty() {
            frame.render_widget(
                Paragraph::new(
                    "\n  Nothing to draw yet. The map shows the people and things in the facts known now.",
                )
                .fg(MUTED)
                .block(block),
                area,
            );
            return;
        }
        let (map, card) = if side {
            let [map, card] =
                Layout::horizontal([Constraint::Percentage(66), Constraint::Percentage(34)])
                    .areas(area);
            (map, Some(card))
        } else {
            (area, None)
        };
        let inner = block.inner(map);
        self.canvas.set((inner.width, inner.height));
        let (x_bounds, y_bounds) = self.bounds(inner.width, inner.height);
        let near = self.near();
        let labels = self.labels(&near, inner.width, inner.height);
        let canvas = Canvas::default()
            .block(block)
            .marker(Marker::Braille)
            .x_bounds(x_bounds)
            .y_bounds(y_bounds)
            .paint(|ctx| {
                let lit = |edge: &Edge| edge.from == self.selected || edge.to == self.selected;
                let stroke = |edge: &Edge, color| Stroke {
                    x1: self.nodes[edge.from].x,
                    y1: self.nodes[edge.from].y,
                    x2: self.nodes[edge.to].x,
                    y2: self.nodes[edge.to].y,
                    color,
                };
                // Mentions link most nodes, and all of them at once would fill every cell. They show
                // for the selected node only.
                for edge in &self.edges {
                    if !lit(edge) && edge.predicate.is_some() {
                        ctx.draw(&stroke(edge, EDGE));
                    }
                }
                ctx.layer();
                for edge in self.edges.iter().filter(|edge| lit(edge)) {
                    ctx.draw(&stroke(edge, ACCENT));
                }
                for (x, y, predicate) in &labels.predicates {
                    let style = Style::new().fg(MUTED).italic();
                    ctx.print(*x, *y, Span::styled(predicate.clone(), style));
                }
                // The selected node last, so its name stays whole.
                let mut order: Vec<usize> = (0..self.nodes.len()).collect();
                order.sort_by_key(|at| *at == self.selected);
                for at in order {
                    let node = &self.nodes[at];
                    let (dot, name_style) = if at == self.selected {
                        (
                            Span::styled("◉", Style::new().fg(ACCENT).bold()),
                            Style::new().fg(ACCENT).bold(),
                        )
                    } else if near.contains(&at) {
                        (
                            Span::styled("●", Style::new().fg(self.color(node))),
                            Style::new(),
                        )
                    } else {
                        (
                            Span::styled("●", Style::new().fg(self.color(node))),
                            Style::new().fg(MUTED),
                        )
                    };
                    let mut spans = vec![dot];
                    if labels.named.contains(&at) {
                        spans.push(Span::styled(label(node), name_style));
                    }
                    ctx.print(node.x, node.y, Line::from(spans));
                }
            });
        frame.render_widget(canvas, map);
        if let Some(card) = card {
            self.draw_card(frame, card);
        }
    }

    fn legend(&self) -> Line<'static> {
        let mut spans = vec![Span::raw(" ")];
        for (at, kind) in self.kinds.iter().take(KIND_COLORS.len()).enumerate() {
            spans.push(Span::styled("● ", Style::new().fg(KIND_COLORS[at])));
            spans.push(Span::styled(
                format!("{}  ", humanize(kind)),
                Style::new().fg(MUTED),
            ));
        }
        if self.left_out > 0 {
            spans.push(Span::styled(
                format!("{} least linked not shown ", self.left_out),
                Style::new().fg(MUTED),
            ));
        }
        Line::from(spans)
    }

    fn draw_card(&self, frame: &mut Frame, area: Rect) {
        let Some(node) = self.selected() else {
            return;
        };
        let field = |name: &str, value: String| {
            Line::from(vec![
                Span::styled(format!("{name:<8}"), Style::new().fg(MUTED)),
                Span::raw(value),
            ])
        };
        let mut lines = vec![
            Line::from(clean(&node.name)).fg(ACCENT).bold(),
            Line::default(),
            field("Kind", humanize(&node.kind)),
            field("Facts", node.facts.to_string()),
            field("Links", node.degree.to_string()),
            Line::default(),
            Line::from("Enter lists the facts").fg(MUTED),
        ];
        let mut linked: Vec<(&Edge, &Node)> = self
            .edges
            .iter()
            .filter_map(|edge| {
                let other = if edge.from == self.selected {
                    edge.to
                } else if edge.to == self.selected {
                    edge.from
                } else {
                    return None;
                };
                Some((edge, &self.nodes[other]))
            })
            .collect();
        linked.sort_by_key(|(edge, _)| std::cmp::Reverse(edge.facts));
        if !linked.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from("Linked to").bold());
        }
        for (edge, other) in linked {
            let facts = if edge.facts == 1 { "fact" } else { "facts" };
            lines.push(Line::from(vec![
                Span::styled("● ", Style::new().fg(self.color(other))),
                Span::raw(clean(&other.name)),
                Span::styled(format!("  {} {facts}", edge.facts), Style::new().fg(MUTED)),
            ]));
        }
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::new().fg(MUTED))
                    .padding(Padding::horizontal(1))
                    .title(" Selected "),
            ),
            area,
        );
    }
}

/// The web page's force layout, run to the end before drawing so the map appears settled. Same
/// constants, so a scope has the same shape in both.
fn layout(nodes: &mut [Node], edges: &[Edge]) {
    let golden = std::f64::consts::PI * (3.0 - 5f64.sqrt());
    for (at, node) in nodes.iter_mut().enumerate() {
        let radius = 26.0 * ((at + 1) as f64).sqrt();
        node.x = radius * (at as f64 * golden).cos();
        node.y = radius * (at as f64 * golden).sin();
    }
    let mut vx = vec![0.0; nodes.len()];
    let mut vy = vec![0.0; nodes.len()];
    let rounds = if nodes.len() > 200 { 140 } else { 280 };
    for round in 0..rounds {
        let heat = 1.0 - f64::from(round) / f64::from(rounds);
        for a in 0..nodes.len() {
            for b in a + 1..nodes.len() {
                let dx = nodes[a].x - nodes[b].x;
                let dy = nodes[a].y - nodes[b].y;
                let square = (dx * dx + dy * dy).max(64.0);
                let push = 16000.0 / square / square.sqrt();
                vx[a] += dx * push;
                vy[a] += dy * push;
                vx[b] -= dx * push;
                vy[b] -= dy * push;
            }
        }
        for edge in edges {
            let dx = nodes[edge.to].x - nodes[edge.from].x;
            let dy = nodes[edge.to].y - nodes[edge.from].y;
            let distance = dx.hypot(dy).max(1.0);
            // Weaker between busy nodes, so a well linked map does not collapse into a ball.
            let busy = nodes[edge.from].degree.min(nodes[edge.to].degree).max(1);
            let pull = (distance - 170.0) * 0.06 / (busy as f64).sqrt().max(2.0);
            vx[edge.from] += dx / distance * pull;
            vy[edge.from] += dy / distance * pull;
            vx[edge.to] -= dx / distance * pull;
            vy[edge.to] -= dy / distance * pull;
        }
        for (at, node) in nodes.iter_mut().enumerate() {
            vx[at] -= node.x * 0.012;
            vy[at] -= node.y * 0.012;
            node.x += vx[at].clamp(-30.0, 30.0) * heat;
            node.y += vy[at].clamp(-30.0, 30.0) * heat;
            vx[at] *= 0.55;
            vy[at] *= 0.55;
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use chrono::DateTime;
    use memoryos_core::{GraphLink, GraphNode};

    /// Ada lives in Bandung and works on MemoryOS, whose facts mention the VPS twice.
    pub(in crate::tui) fn sample() -> memoryos_core::Graph {
        let node = |id: u128, name: &str, kind: &str, facts| GraphNode {
            id: Uuid::from_u128(id),
            name: name.into(),
            kind: kind.into(),
            facts,
            first_at: DateTime::UNIX_EPOCH,
        };
        let link = |source: u128, target: u128, predicate: Option<&str>, facts| GraphLink {
            source: Uuid::from_u128(source),
            target: Uuid::from_u128(target),
            forward: if predicate.is_some() { facts } else { 0 },
            backward: 0,
            mentions: if predicate.is_some() { 0 } else { facts },
            predicate: predicate.map(Into::into),
            first_at: DateTime::UNIX_EPOCH,
        };
        memoryos_core::Graph {
            nodes: vec![
                node(1, "Ada", "person", 3),
                node(2, "Bandung", "place", 1),
                node(3, "MemoryOS", "place", 3),
                node(4, "VPS", "place", 2),
            ],
            links: vec![
                link(1, 2, Some("lives_in"), 1),
                link(1, 3, Some("works_on"), 1),
                link(3, 4, None, 2),
            ],
            facts: 5,
            total_nodes: 4,
            total_links: 3,
        }
    }

    // spec: graph-links.R-012
    #[test]
    fn the_servers_nodes_and_links_become_the_map() {
        let graph = Graph::new(sample());
        let names: Vec<&str> = graph.nodes.iter().map(|node| node.name.as_str()).collect();
        assert_eq!(names, ["Ada", "Bandung", "MemoryOS", "VPS"]);
        let degrees: Vec<usize> = graph.nodes.iter().map(|node| node.degree).collect();
        assert_eq!(degrees, [2, 1, 2, 1]);
        assert_eq!(graph.edges[2].facts, 2);
        assert_eq!(graph.kinds, ["person", "place"]);
        // The map opens on the most linked node.
        assert_eq!(graph.selected().map(|node| node.name.as_str()), Some("Ada"));
    }

    #[test]
    fn hop_moves_to_the_nearest_node_in_that_direction() {
        let mut graph = Graph::new(sample());
        for (node, (x, y)) in
            graph
                .nodes
                .iter_mut()
                .zip([(0.0, 0.0), (100.0, 10.0), (0.0, 100.0), (300.0, 0.0)])
        {
            node.x = x;
            node.y = y;
        }
        graph.selected = 0;
        graph.hop(Direction::Right);
        assert_eq!(graph.selected().map(|n| n.name.as_str()), Some("Bandung"));
        graph.hop(Direction::Right);
        assert_eq!(graph.selected().map(|n| n.name.as_str()), Some("VPS"));
        // Nothing further right: the selection stays.
        graph.hop(Direction::Right);
        assert_eq!(graph.selected().map(|n| n.name.as_str()), Some("VPS"));
        graph.selected = 0;
        graph.hop(Direction::Up);
        assert_eq!(graph.selected().map(|n| n.name.as_str()), Some("MemoryOS"));
    }

    #[test]
    fn find_selects_by_name_and_reload_keeps_the_selection() {
        let mut graph = Graph::new(sample());
        assert!(graph.find("vp"));
        let id = graph.selected().expect("node").id;
        assert!(!graph.find("nobody"));
        let mut again = Graph::new(sample());
        again.keep_selection(id);
        assert_eq!(again.selected().map(|n| n.name.as_str()), Some("VPS"));
    }

    #[test]
    fn a_name_that_would_cover_another_one_is_left_out() {
        let mut graph = Graph::new(sample());
        // Bandung sits right of Ada in the same row. The others are far away.
        let places = [(0.0, 0.0), (6.0, 0.0), (0.0, 400.0), (400.0, 400.0)];
        for (node, (x, y)) in graph.nodes.iter_mut().zip(places) {
            node.x = x;
            node.y = y;
        }
        graph.selected = 1;
        let labels = graph.labels(&graph.near(), 100, 40);
        assert_eq!(labels.named, HashSet::from([1, 2, 3]));
    }

    #[test]
    fn layout_spreads_nodes_apart() {
        let graph = Graph::new(sample());
        for (at, a) in graph.nodes.iter().enumerate() {
            assert!(a.x.is_finite() && a.y.is_finite());
            for b in &graph.nodes[at + 1..] {
                assert!(
                    (a.x - b.x).hypot(a.y - b.y) > 20.0,
                    "{} and {} overlap",
                    a.name,
                    b.name
                );
            }
        }
    }
}
