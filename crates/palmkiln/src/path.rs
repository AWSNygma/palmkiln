//! Pathfinding on grids: A* between two cells (Godot's `AStarGrid2D`) and flow fields that
//! route any number of units to one goal at once (as RTS games do for crowds).

use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Which neighbours a step can go to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moves {
    Four,
    /// Diagonals too, but never squeezing between two blocked cells or cutting a corner.
    Eight,
}

/// A grid of movement costs. 0 or less blocks a cell; 1 is plain ground; higher is slower
/// (mud, water). Coordinates are (x, y) with (0, 0) at the top left.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub w: u32,
    pub h: u32,
    pub cost: Vec<f32>,
    pub moves: Moves,
}

const SQRT2: f32 = std::f32::consts::SQRT_2;

impl Grid {
    pub fn new(w: u32, h: u32, moves: Moves) -> Grid {
        Grid { w, h, cost: vec![1.0; (w * h) as usize], moves }
    }

    /// From a wall map (`true` blocks), such as `TileMap::walls`.
    pub fn from_walls(w: u32, h: u32, walls: &[bool], moves: Moves) -> Grid {
        let mut g = Grid::new(w, h, moves);
        for (c, &wall) in g.cost.iter_mut().zip(walls) {
            if wall {
                *c = 0.0;
            }
        }
        g
    }

    pub fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h
    }

    fn idx(&self, x: i32, y: i32) -> usize {
        (y as u32 * self.w + x as u32) as usize
    }

    pub fn passable(&self, x: i32, y: i32) -> bool {
        self.in_bounds(x, y) && self.cost[self.idx(x, y)] > 0.0
    }

    pub fn set_cost(&mut self, x: i32, y: i32, c: f32) {
        if self.in_bounds(x, y) {
            let i = self.idx(x, y);
            self.cost[i] = c;
        }
    }

    pub fn set_blocked(&mut self, x: i32, y: i32, blocked: bool) {
        self.set_cost(x, y, if blocked { 0.0 } else { 1.0 });
    }

    /// Neighbours of (x, y) with the cost of stepping there.
    fn neighbours(&self, x: i32, y: i32, out: &mut Vec<((i32, i32), f32)>) {
        out.clear();
        const D4: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
        const DD: [(i32, i32); 4] = [(1, 1), (1, -1), (-1, 1), (-1, -1)];
        for (dx, dy) in D4 {
            let (nx, ny) = (x + dx, y + dy);
            if self.passable(nx, ny) {
                out.push(((nx, ny), self.cost[self.idx(nx, ny)]));
            }
        }
        if self.moves == Moves::Eight {
            for (dx, dy) in DD {
                let (nx, ny) = (x + dx, y + dy);
                if self.passable(nx, ny) && self.passable(x + dx, y) && self.passable(x, y + dy) {
                    out.push(((nx, ny), self.cost[self.idx(nx, ny)] * SQRT2));
                }
            }
        }
    }

    /// Distance at `scale` per step: with `scale` the cheapest passable cell's cost it never
    /// overestimates, so A* stays optimal with cells cheaper than 1 (roads).
    fn heuristic(&self, a: (i32, i32), b: (i32, i32), scale: f32) -> f32 {
        let (dx, dy) = ((a.0 - b.0).abs() as f32, (a.1 - b.1).abs() as f32);
        scale
            * match self.moves {
                Moves::Four => dx + dy,
                Moves::Eight => dx.max(dy) + (SQRT2 - 1.0) * dx.min(dy),
            }
    }

    /// The cheapest passable cell's cost (1 on a plain grid; at most 1 is used).
    fn min_cost(&self) -> f32 {
        self.cost.iter().copied().filter(|&c| c > 0.0).fold(1.0f32, f32::min)
    }

    /// The cheapest path from `start` to `goal`, both included, or `None` if unreachable.
    pub fn find_path(&self, start: (i32, i32), goal: (i32, i32)) -> Option<Vec<(i32, i32)>> {
        if !self.passable(start.0, start.1) || !self.passable(goal.0, goal.1) {
            return None;
        }
        let n = (self.w * self.h) as usize;
        let mut g = vec![f32::INFINITY; n];
        let mut came = vec![u32::MAX; n];
        let mut open = BinaryHeap::new();
        let si = self.idx(start.0, start.1);
        g[si] = 0.0;
        let k = self.min_cost();
        open.push(Node { f: self.heuristic(start, goal, k), cell: start });
        let mut nb = Vec::with_capacity(8);
        while let Some(Node { cell, f }) = open.pop() {
            let ci = self.idx(cell.0, cell.1);
            if cell == goal {
                let mut path = vec![goal];
                let mut i = ci;
                while i != si {
                    i = came[i] as usize;
                    path.push(((i as u32 % self.w) as i32, (i as u32 / self.w) as i32));
                }
                path.reverse();
                return Some(path);
            }
            if f > g[ci] + self.heuristic(cell, goal, k) + 1e-4 {
                continue; // a stale entry
            }
            self.neighbours(cell.0, cell.1, &mut nb);
            for &(next, step) in &nb {
                let ni = self.idx(next.0, next.1);
                let cand = g[ci] + step;
                if cand < g[ni] {
                    g[ni] = cand;
                    came[ni] = ci as u32;
                    open.push(Node { f: cand + self.heuristic(next, goal, k), cell: next });
                }
            }
        }
        None
    }

    /// A flow field toward `goals`: for every cell, the cost to the nearest goal and the
    /// direction to step. One field routes any number of units.
    pub fn flow_field(&self, goals: &[(i32, i32)]) -> FlowField {
        let n = (self.w * self.h) as usize;
        let mut dist = vec![f32::INFINITY; n];
        let mut open = BinaryHeap::new();
        for &g in goals {
            if self.passable(g.0, g.1) {
                let i = self.idx(g.0, g.1);
                dist[i] = 0.0;
                open.push(Node { f: 0.0, cell: g });
            }
        }
        // The cell each one was reached from.
        let mut from = vec![(0i8, 0i8); n];
        let mut nb = Vec::with_capacity(8);
        while let Some(Node { f, cell }) = open.pop() {
            let ci = self.idx(cell.0, cell.1);
            if f > dist[ci] {
                continue;
            }
            self.neighbours(cell.0, cell.1, &mut nb);
            for &(next, _) in &nb {
                // Cost of leaving `next` toward `cell` (symmetric on diagonals).
                let diag = next.0 != cell.0 && next.1 != cell.1;
                let step = self.cost[ci] * if diag { SQRT2 } else { 1.0 };
                let ni = self.idx(next.0, next.1);
                let d = f + step;
                if d < dist[ni] {
                    dist[ni] = d;
                    from[ni] = ((cell.0 - next.0) as i8, (cell.1 - next.1) as i8);
                    open.push(Node { f: d, cell: next });
                }
            }
        }
        let mut dir = vec![(0i8, 0i8); n];
        for y in 0..self.h as i32 {
            for x in 0..self.w as i32 {
                let i = self.idx(x, y);
                if !dist[i].is_finite() || dist[i] == 0.0 {
                    continue;
                }
                self.neighbours(x, y, &mut nb);
                // The step that gives this cell its distance: the neighbour's distance plus
                // the cost of entering it, not the neighbour's distance alone (which would
                // walk into mud that happens to be nearer the goal).
                // Only ever nearer the goal: past a huge cost, distances round to the same
                // number, and equal neighbours would send a unit back and forth.
                let best = nb.iter().filter(|a| dist[self.idx(a.0 .0, a.0 .1)] < dist[i]).min_by(|a, b| (dist[self.idx(a.0 .0, a.0 .1)] + a.1).total_cmp(&(dist[self.idx(b.0 .0, b.0 .1)] + b.1))).map(|&(c, _)| c);
                dir[i] = best.map_or(from[i], |c| ((c.0 - x) as i8, (c.1 - y) as i8));
            }
        }
        FlowField { w: self.w, h: self.h, dist, dir }
    }
}

#[derive(PartialEq)]
struct Node {
    f: f32,
    cell: (i32, i32),
}
impl Eq for Node {}
impl Ord for Node {
    fn cmp(&self, o: &Self) -> Ordering {
        o.f.total_cmp(&self.f).then_with(|| self.cell.cmp(&o.cell))
    }
}
impl PartialOrd for Node {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// Costs and steps toward the goals of `Grid::flow_field`.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowField {
    pub w: u32,
    pub h: u32,
    /// Cost to the nearest goal (infinite where unreachable).
    pub dist: Vec<f32>,
    /// Step toward it: -1, 0 or 1 on each axis; (0, 0) at goals and unreachable cells.
    pub dir: Vec<(i8, i8)>,
}

impl FlowField {
    pub fn step(&self, x: i32, y: i32) -> (i8, i8) {
        if x < 0 || y < 0 || x as u32 >= self.w || y as u32 >= self.h {
            return (0, 0);
        }
        self.dir[(y as u32 * self.w + x as u32) as usize]
    }

    pub fn cost(&self, x: i32, y: i32) -> f32 {
        if x < 0 || y < 0 || x as u32 >= self.w || y as u32 >= self.h {
            return f32::INFINITY;
        }
        self.dist[(y as u32 * self.w + x as u32) as usize]
    }
}

/// Drop cells that lie on a straight run (fewer waypoints for movement code).
pub fn simplify(path: &[(i32, i32)]) -> Vec<(i32, i32)> {
    if path.len() < 3 {
        return path.to_vec();
    }
    let mut out = vec![path[0]];
    for w in path.windows(3) {
        let (a, b, c) = (w[0], w[1], w[2]);
        if (b.0 - a.0, b.1 - a.1) != (c.0 - b.0, c.1 - b.1) {
            out.push(b);
        }
    }
    out.push(*path.last().expect("non-empty"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maze() -> Grid {
        let rows = ["..........", ".########.", ".#......#.", ".#.#..#.#.", "...#..#...", "####..####"];
        let walls: Vec<bool> = rows.iter().flat_map(|r| r.chars().map(|c| c == '#')).collect();
        Grid::from_walls(10, 6, &walls, Moves::Four)
    }

    #[test]
    fn astar_finds_shortest_paths() {
        let g = maze();
        let p = g.find_path((0, 0), (4, 4)).unwrap();
        assert_eq!(p.first(), Some(&(0, 0)));
        assert_eq!(p.last(), Some(&(4, 4)));
        assert!(p.windows(2).all(|w| (w[0].0 - w[1].0).abs() + (w[0].1 - w[1].1).abs() == 1));
        assert!(p.iter().all(|&(x, y)| g.passable(x, y)));
        // Shortest: compare with the flow field's cost.
        let f = g.flow_field(&[(4, 4)]);
        assert_eq!((p.len() - 1) as f32, f.cost(0, 0));
        assert!(g.find_path((0, 0), (1, 1)).is_none(), "wall goal");
        let mut closed = Grid::new(3, 3, Moves::Four);
        closed.set_blocked(1, 0, true);
        closed.set_blocked(1, 1, true);
        closed.set_blocked(1, 2, true);
        assert!(closed.find_path((0, 0), (2, 2)).is_none(), "unreachable");
    }

    #[test]
    fn diagonals_dont_cut_corners_and_costs_steer() {
        let mut g = Grid::new(3, 3, Moves::Eight);
        g.set_blocked(1, 0, true);
        let p = g.find_path((0, 0), (2, 1)).unwrap();
        assert!(!p.contains(&(1, 0)) && p[1] == (0, 1), "{p:?}");
        let mut mud = Grid::new(5, 3, Moves::Four);
        for x in 1..4 {
            mud.set_cost(x, 1, 10.0);
        }
        let p = mud.find_path((0, 1), (4, 1)).unwrap();
        assert!(p.iter().all(|&(_, y)| y != 1 || p.first() == Some(&(0, y)) || p.last() == Some(&(4, y))), "goes round the mud: {p:?}");
    }

    #[test]
    fn flow_fields_point_downhill() {
        let g = maze();
        let f = g.flow_field(&[(4, 4)]);
        let (mut x, mut y) = (9, 5 - 1);
        let mut steps = 0;
        while (x, y) != (4, 4) && steps < 100 {
            let (dx, dy) = f.step(x, y);
            assert!((dx, dy) != (0, 0));
            x += dx as i32;
            y += dy as i32;
            steps += 1;
        }
        assert_eq!((x, y), (4, 4));
        assert_eq!(f.step(1, 1), (0, 0), "walls have no direction");
        assert_eq!(simplify(&[(0, 0), (1, 0), (2, 0), (2, 1), (2, 2)]), vec![(0, 0), (2, 0), (2, 2)]);
    }

    /// The cost of walking `path` (each step pays for the cell it enters).
    fn walk_cost(g: &Grid, path: &[(i32, i32)]) -> f32 {
        path.windows(2).map(|w| g.cost[g.idx(w[1].0, w[1].1)] * if w[0].0 != w[1].0 && w[0].1 != w[1].1 { SQRT2 } else { 1.0 }).sum()
    }

    #[test]
    fn following_a_flow_field_costs_what_it_says() {
        // Mud right next to the goal: the field's distance goes around it, and so must its
        // directions.
        let mut g = Grid::new(3, 2, Moves::Four);
        g.set_cost(1, 0, 10.0);
        let f = g.flow_field(&[(0, 0)]);
        assert_eq!(f.cost(2, 0), 4.0);
        assert_ne!(f.step(2, 0), (-1, 0), "doesn't step into the mud");
        // On a random weighted grid, following the field from every cell costs its distance.
        for moves in [Moves::Four, Moves::Eight] {
            let mut g = Grid::new(12, 9, moves);
            let mut rng = crate::rng::Rng::new(3);
            for c in g.cost.iter_mut() {
                *c = if rng.chance(0.15) { 0.0 } else { rng.range(0.2, 6.0) };
            }
            g.cost[0] = 1.0;
            let f = g.flow_field(&[(0, 0)]);
            for y in 0..9 {
                for x in 0..12 {
                    if !f.cost(x, y).is_finite() || (x, y) == (0, 0) {
                        continue;
                    }
                    let mut path = vec![(x, y)];
                    while *path.last().unwrap() != (0, 0) && path.len() < 200 {
                        let (px, py) = *path.last().unwrap();
                        let (dx, dy) = f.step(px, py);
                        path.push((px + dx as i32, py + dy as i32));
                    }
                    assert!((walk_cost(&g, &path) - f.cost(x, y)).abs() < 1e-3, "{moves:?} from {:?}: {} vs {}", (x, y), walk_cost(&g, &path), f.cost(x, y));
                }
            }
        }
    }

    #[test]
    fn astar_is_optimal_with_roads_cheaper_than_one() {
        let mut g = Grid::new(7, 3, Moves::Four);
        for x in 0..7 {
            g.set_cost(x, 0, 0.1);
        }
        let p = g.find_path((0, 2), (6, 2)).unwrap();
        let field = g.flow_field(&[(6, 2)]);
        // The flow field's Dijkstra distance from start is the optimum.
        assert!((walk_cost(&g, &p) - field.cost(0, 2)).abs() < 1e-4, "{} vs {}", walk_cost(&g, &p), field.cost(0, 2));
    }

    #[test]
    fn a_flow_field_gets_there_past_a_huge_cost() {
        let mut g = Grid::new(12, 3, Moves::Four);
        for y in 0..3 {
            g.set_cost(4, y, 1.0e9);
        }
        let f = g.flow_field(&[(0, 1)]);
        for start in [(8, 1), (11, 2), (5, 0)] {
            let (mut x, mut y) = start;
            for _ in 0..40 {
                let d = f.step(x, y);
                (x, y) = (x + d.0 as i32, y + d.1 as i32);
            }
            assert_eq!((x, y), (0, 1), "from {start:?}");
        }
    }
}
