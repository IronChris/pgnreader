//! SCID-style game-tree layout: positions for every node of the loaded
//! game, drawn left-to-right with the PGN mainline as a straight line and
//! sidelines/branches hanging below their parent.
//!
//! Pure geometry over a [`TreeSource`] (implemented by `BoardState`): no
//! egui, no I/O, fully unit-testable. The UI layer maps [`TreePoint::pos`]
//! through its scroll offset and paints nodes/edges; click targets are the
//! recorded rects (see app.rs).

/// Fallback horizontal spacing between plies (columns), in points, used
/// when the caller has no measured column width (tests, and any future
/// headless layout). The UI derives the real column width from the
/// measured SAN glyph widths (see `App::tree_column_width`) and passes
/// it to [`layout`], so labels never overlap whatever font is active.
pub const TREE_DX: f32 = 28.0;
/// Vertical spacing between rows, in points. Sized to leave room for the
/// SAN label drawn under each node (10px text below the node's bottom
/// edge), so labels never collide with the next row's edges.
pub const TREE_DY: f32 = 24.0;
/// Node radius, in points.
pub const TREE_RADIUS: f32 = 5.0;
/// Margin around the laid-out content, in points.
pub const TREE_MARGIN: f32 = 8.0;
/// Hard cap on laid-out nodes (the noisiest course game has ~1171
/// variations; the cap keeps layout O(n) and painting cheap). Subtrees
/// beyond the cap collapse to a `+N` marker on their parent.
pub const MAX_TREE_NODES: usize = 2000;

/// One laid-out node.
#[derive(Debug, Clone, PartialEq)]
pub struct TreePoint {
    /// Index into the board's node array.
    pub node: usize,
    /// Center position in tree-view coordinates (y grows downward).
    pub pos: [f32; 2],
    /// True when the node is on the PGN mainline (drawn on the main line).
    pub is_mainline: bool,
    /// Halfmoves from the root (== the board node's ply).
    pub ply: u32,
    /// When true, the node's subtree was clipped by the node cap and the
    /// UI draws a `+N` marker instead of its descendants (`hidden` counts
    /// the omitted subtree nodes).
    pub clipped: bool,
    /// Number of subtree nodes omitted by the cap (0 when not clipped).
    pub hidden: usize,
}

/// One drawn edge (parent → child node indices).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeEdge {
    pub parent: usize,
    pub child: usize,
}

/// The laid-out tree: points (in placement order), edges, and the content
/// extent. `points[i].node` identifies a node; every non-root node appears
/// exactly once.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeLayout {
    pub points: Vec<TreePoint>,
    pub edges: Vec<TreeEdge>,
    /// Content extent (width, height) including the margin.
    pub size: [f32; 2],
}

/// The board facts the layout needs — implemented by `BoardState` (and by
/// small fakes in tests).
pub trait TreeSource {
    /// Parent of `node` (None for the root).
    fn tree_parent(&self, node: usize) -> Option<usize>;
    /// Children of `node`, in tree order (PGN order: mainline first, then
    /// variations in replay order).
    fn tree_children(&self, node: usize) -> Vec<usize>;
    /// Ply (halfmoves from the root) of `node`.
    fn tree_ply(&self, node: usize) -> u32;
    /// The exact PGN mainline, root to end (inclusive), as node indices.
    fn mainline_chain(&self) -> Vec<usize>;
}

impl TreeSource for crate::board::BoardState {
    fn tree_parent(&self, node: usize) -> Option<usize> {
        self.nodes[node].parent
    }
    fn tree_children(&self, node: usize) -> Vec<usize> {
        self.nodes[node].children.clone()
    }
    fn tree_ply(&self, node: usize) -> u32 {
        self.nodes[node].ply
    }
    fn mainline_chain(&self) -> Vec<usize> {
        crate::board::BoardState::mainline_chain(self)
    }
}

/// Lay out the whole game tree.
///
/// The mainline is a straight horizontal line (one column per ply, all on
/// the top row). Every off-mainline child hangs below its parent: a
/// subtree's vertical extent is the sum of its leaves' rows, so siblings
/// and their descendants never overlap, and each subtree's root sits
/// midway between its children's rows (a clean fan-out). The node cap
/// stops expansion: once [`MAX_TREE_NODES`] points are placed, further
/// subtrees are marked `clipped` on their parent instead.
pub fn layout(src: &dyn TreeSource, dx: f32) -> TreeLayout {
    let mainline = src.mainline_chain();
    let mainline_set: std::collections::HashSet<usize> = mainline.iter().copied().collect();

    let mut points: Vec<TreePoint> = Vec::new();
    let mut edges: Vec<TreeEdge> = Vec::new();

    // Pass 1: the mainline — one column per ply on the top row, linked by
    // an edge between consecutive moves (the root has no incoming edge).
    let top_y = TREE_MARGIN + TREE_DY / 2.0;
    for (i, &node) in mainline.iter().enumerate() {
        points.push(TreePoint {
            node,
            pos: [TREE_MARGIN + i as f32 * dx, top_y],
            is_mainline: true,
            ply: src.tree_ply(node),
            clipped: false,
            hidden: 0,
        });
        if let Some(&prev) = mainline.get(i.wrapping_sub(1)) {
            edges.push(TreeEdge {
                parent: prev,
                child: node,
            });
        }
    }

    // Pass 2: off-mainline subtrees, hung below the mainline in tree order.
    // The budget is the global cap; `layout_subtree` stops expanding once
    // it is spent (further children collapse into the parent's +N marker).
    //
    // Column semantics: a sideline's column is the BRANCH PARENT's column,
    // not the ply of the moves inside it. PGN semantics: a `(...)` after
    // move M is an alternative to M and branches from M's ORIGIN (the
    // position before M), so the group's first move replays the same move
    // number as M's predecessor (Berlin: `3.Bb5 a6 (3...Nf6) 4.Ba4` — Nf6
    // sits in the same column as Bb5, replacing a6). The subtree is
    // re-columned as a whole: its root lands on the branch parent's column
    // and descendants shift by the same delta.
    let mut cursor = top_y + TREE_DY; // first free row below the mainline
                                      // Once the cap is spent, STOP laying out further sidelines entirely: the
                                      // `+N` markers from `layout_subtree` already communicate the clipping,
                                      // and pushing one marker per remaining child would itself be unbounded
                                      // (a variation-heavy game has thousands of roots).
    'sidelines: for (mi, &node) in mainline.iter().enumerate() {
        for &child in &src.tree_children(node) {
            if mainline_set.contains(&child) {
                continue; // the mainline successor is already placed
            }
            if points.len() >= MAX_TREE_NODES {
                break 'sidelines;
            }
            let budget = MAX_TREE_NODES - points.len();
            let (mut sub_points, sub_edges, height) =
                layout_subtree(src, child, node, cursor, budget, dx);
            let shift = mi as f32 * dx - src.tree_ply(child) as f32 * dx;
            if shift.abs() > f32::EPSILON {
                for p in sub_points.iter_mut() {
                    p.pos[0] += shift;
                }
            }
            points.extend(sub_points);
            edges.extend(sub_edges);
            cursor += height;
        }
    }

    let width = TREE_MARGIN * 2.0 + (mainline.len() as f32 - 1.0).max(0.0) * dx;
    let height = cursor + TREE_DY / 2.0;
    TreeLayout {
        points,
        edges,
        size: [width.max(TREE_MARGIN * 2.0), height.max(TREE_MARGIN * 2.0)],
    }
}

/// Lay out the subtree rooted at `root` (a child of `parent`), starting at
/// row `y0`. Returns the placed points (root LAST, after its children),
/// the edges among them plus the parent→root edge, and the total vertical
/// extent consumed (>= one row).
fn layout_subtree(
    src: &dyn TreeSource,
    root: usize,
    parent: usize,
    y0: f32,
    budget: usize,
    dx: f32,
) -> (Vec<TreePoint>, Vec<TreeEdge>, f32) {
    let mut points = Vec::new();
    let mut edges = vec![TreeEdge {
        parent,
        child: root,
    }];
    let x = TREE_MARGIN + src.tree_ply(root) as f32 * dx;

    // Children first (pre-order), stacked from y0 downward; expansion stops
    // once `budget` nodes are placed (the rest collapse into this root's
    // +N marker). Each placed child consumes at least one slot (itself),
    // so the recursion terminates and the global cap holds.
    let mut child_ys = Vec::new();
    let mut y = y0;
    let mut clipped = false;
    let mut hidden = 0;
    // Nodes placed by the children so far (the root itself is added after
    // the loop, so the child budget is `budget - 1`).
    let mut used = 0;
    for &child in &src.tree_children(root) {
        if used + 1 > budget.saturating_sub(1) {
            // Budget reached: collapse the rest into a +N marker on this root.
            clipped = true;
            hidden += count_subtree(src, child);
            continue;
        }
        let sub_budget = budget.saturating_sub(1).saturating_sub(used);
        let (mut sub, mut sub_edges, height) = layout_subtree(src, child, root, y, sub_budget, dx);
        used += sub.len();
        edges.append(&mut sub_edges);
        points.append(&mut sub);
        // The child's row: its subtree's vertical center.
        child_ys.push(y + height / 2.0);
        y += height;
    }

    // The root sits midway between its children's rows (or one row down
    // from y0 when leaf), so edges fan out cleanly.
    let root_y = if child_ys.is_empty() {
        y0 + TREE_DY / 2.0
    } else {
        (child_ys.first().copied().unwrap_or(y0) + child_ys.last().copied().unwrap_or(y0)) / 2.0
    };
    points.push(TreePoint {
        node: root,
        pos: [x, root_y],
        is_mainline: false,
        ply: src.tree_ply(root),
        clipped,
        hidden,
    });

    let height = (y - y0).max(TREE_DY);
    (points, edges, height)
}

/// Node count of the subtree rooted at `node` (the node itself plus all
/// descendants) — used for the cap's `+N` marker.
fn count_subtree(src: &dyn TreeSource, node: usize) -> usize {
    1 + src
        .tree_children(node)
        .iter()
        .map(|&c| count_subtree(src, c))
        .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::BoardState;

    const OPERA: &str = include_str!("../examples/opera_game.pgn");

    /// Berlin-style fixture: `3...Nf6` is an alternative to the played
    /// `3...a6`, and the Nf6 line itself contains a sub-variation.
    const VAR_PGN: &str = "[Event \"var\"][Site \"-\"][Date \"2026.01.01\"]\n\
        [Round \"-\"][White \"A\"][Black \"B\"][Result \"*\"]\n\n\
        1.e4 e5 2.Nf3 Nc6 3.Bb5 a6 (3...Nf6 4.Ba4 (4.d4 exd4 5.c3) 4...Nd4) 4.Ba4 Nf6 *\n";

    fn board(pgn: &str) -> BoardState {
        let games = crate::pgn::parse(pgn).unwrap();
        BoardState::from_game(&games[0]).unwrap()
    }

    #[test]
    fn opera_mainline_is_a_straight_line() {
        let b = board(OPERA);
        let layout = layout(&b, TREE_DX);
        // 33 plies + root = 34 nodes, all mainline, no sidelines.
        assert_eq!(b.nodes.len(), 34);
        assert_eq!(layout.points.len(), 34);
        assert!(layout.points.iter().all(|p| p.is_mainline));
        // One column per ply: x grows strictly with ply; y is constant.
        let ys: std::collections::HashSet<i32> = layout
            .points
            .iter()
            .map(|p| (p.pos[1] * 4.0) as i32)
            .collect();
        assert_eq!(ys.len(), 1, "mainline is horizontal");
        let mut prev_x = -1.0;
        for p in &layout.points {
            assert!(p.pos[0] > prev_x, "columns advance left-to-right");
            prev_x = p.pos[0];
        }
        // The mainline end node is the last column.
        let end = *b.mainline_chain().last().unwrap();
        let last = layout.points.last().unwrap();
        assert_eq!(last.node, end);
        assert_eq!(last.ply, 33);
        // A pure mainline is a chain: one edge per node but the root, each
        // linking consecutive moves; the extent covers the chain.
        assert_eq!(layout.edges.len(), 33);
        for (i, e) in layout.edges.iter().enumerate() {
            assert_eq!(e.parent, b.mainline_chain()[i]);
            assert_eq!(e.child, b.mainline_chain()[i + 1]);
        }
        assert!(layout.size[0] > 30.0 * TREE_DX);
    }

    #[test]
    fn sidelines_hang_below_their_branch() {
        let b = board(VAR_PGN);
        let layout = layout(&b, TREE_DX);
        // Every node is placed exactly once.
        assert_eq!(layout.points.len(), b.nodes.len());
        let mut seen: Vec<usize> = layout.points.iter().map(|p| p.node).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), b.nodes.len(), "no duplicates, none missing");

        // The mainline nodes sit on the top row; the Nf6 sideline (and its
        // sub-variation) hang BELOW it.
        let mainline_ys: std::collections::HashSet<i32> = layout
            .points
            .iter()
            .filter(|p| p.is_mainline)
            .map(|p| (p.pos[1] * 4.0) as i32)
            .collect();
        assert_eq!(mainline_ys.len(), 1);
        let mainline_y = *mainline_ys.iter().next().unwrap();
        for p in layout.points.iter().filter(|p| !p.is_mainline) {
            assert!(
                (p.pos[1] * 4.0) as i32 > mainline_y,
                "sideline node {} hangs below the mainline",
                p.node
            );
        }

        // Edges: exactly one per placed non-root node, each matching the
        // board's parent (the root has no incoming edge).
        let placed: std::collections::HashSet<usize> =
            layout.points.iter().map(|p| p.node).collect();
        let expected = placed.len() - 1;
        assert_eq!(layout.edges.len(), expected, "one edge per placed node");
        for e in &layout.edges {
            assert_eq!(b.nodes[e.child].parent, Some(e.parent));
            assert!(placed.contains(&e.child));
        }

        // Subtree roots fan out between their children: the Nf6 sideline's
        // y sits between its two children's rows (Ba4-line and the d4 line).
        let nf6 = b
            .nodes
            .iter()
            .position(|n| n.san.as_deref() == Some("Nf6"))
            .unwrap();
        let nf6_pt = layout.points.iter().find(|p| p.node == nf6).unwrap();
        let children: Vec<f32> = b.nodes[nf6]
            .children
            .iter()
            .map(|&c| layout.points.iter().find(|p| p.node == c).unwrap().pos[1])
            .collect();
        assert!(
            nf6_pt.pos[1] >= children.iter().copied().fold(f32::MIN, f32::min)
                && nf6_pt.pos[1] <= children.iter().copied().fold(f32::MAX, f32::max),
            "sideline root sits between its children's rows"
        );
    }

    /// A star-shaped fake: root with `branches` children, each a chain of
    /// `chain_len` nodes (node ids: root 0; branch b chain nodes are
    /// 1 + b*chain_len ..). Used to exercise the node cap deterministically.
    struct Star {
        branches: usize,
        chain_len: usize,
    }
    impl TreeSource for Star {
        fn tree_parent(&self, node: usize) -> Option<usize> {
            if node == 0 {
                None
            } else {
                let idx = node - 1;
                let pos = idx % self.chain_len;
                Some(if pos == 0 { 0 } else { node - 1 })
            }
        }
        fn tree_children(&self, node: usize) -> Vec<usize> {
            if node == 0 {
                (1..=self.branches * self.chain_len).collect()
            } else {
                let idx = node - 1;
                let pos = idx % self.chain_len;
                if pos + 1 < self.chain_len {
                    vec![node + 1]
                } else {
                    Vec::new()
                }
            }
        }
        fn tree_ply(&self, node: usize) -> u32 {
            if node == 0 {
                0
            } else {
                ((node - 1) % self.chain_len + 1) as u32
            }
        }
        fn mainline_chain(&self) -> Vec<usize> {
            (0..=self.chain_len).collect()
        }
    }

    #[test]
    fn node_cap_bounds_the_layout() {
        // 300 branches x 20 plies = 6001 nodes; the cap must stop expansion.
        let star = Star {
            branches: 300,
            chain_len: 20,
        };
        let layout = layout(&star, TREE_DX);
        assert!(
            layout.points.len() <= MAX_TREE_NODES,
            "cap holds: {} points",
            layout.points.len()
        );
        // Clipped parents are marked with a hidden count (the UI draws +N).
        let clipped: Vec<&TreePoint> = layout.points.iter().filter(|p| p.clipped).collect();
        assert!(!clipped.is_empty(), "some parent is marked clipped");
        assert!(clipped.iter().all(|p| p.hidden > 0));
    }

    #[test]
    fn layout_is_deterministic() {
        let b = board(VAR_PGN);
        let a = layout(&b, TREE_DX);
        let c = layout(&b, TREE_DX);
        assert_eq!(a, c, "same board => identical layout");
    }
}
