use std::collections::{HashMap, VecDeque};

use super::matching::Pair;

struct Arc {
    to: usize,
    reverse: usize,
    capacity: usize,
    cost: i64,
}

/// Minimize the cost of transporting text mass or leaving it unmatched on either side.
/// Eliminating the insertion/deletion variables gives a saving of `unmatched_cost - cost`
/// on every transported unit of mass. No flow is required between the two sides.
pub(super) fn solve(
    old_mass: &[usize],
    new_mass: &[usize],
    pairs: &mut [Pair],
    unmatched_cost: i64,
    eligible: impl Fn(&Pair) -> bool,
) {
    #[cfg(test)]
    let _timer = crate::performance::time("transport");
    let edges: Vec<_> = pairs
        .iter()
        .enumerate()
        .filter_map(|(i, pair)| (pair.cost < unmatched_cost && eligible(pair)).then_some(i))
        .collect();
    let mass = Mass {
        old: old_mass,
        new: new_mass,
    };
    #[cfg(test)]
    if crate::performance::legacy_matcher() {
        let old: Vec<_> = (0..old_mass.len()).collect();
        let new: Vec<_> = (0..new_mass.len()).collect();
        solve_component(mass, pairs, &edges, &old, &new, unmatched_cost);
        return;
    }

    if edges.is_empty() {
        return;
    }

    let new_start = old_mass.len();
    let mut sets = DisjointSets::new(new_start + new_mass.len());
    for &i in &edges {
        let pair = &pairs[i];
        sets.join(pair.old, new_start + pair.new);
    }
    let mut by_component = HashMap::<_, Vec<_>>::new();
    for i in edges {
        by_component
            .entry(sets.root(pairs[i].old))
            .or_default()
            .push(i);
    }
    for edges in by_component.values() {
        if let [i] = edges.as_slice() {
            let pair = &mut pairs[*i];
            pair.flow = mass.capacity(pair);
            continue;
        }

        // Source arcs retain old-unit order and each vertex retains its arc order.
        // The global FIFO search restricted to a component visits its vertices in
        // the same order: there is no negative residual cycle through the source,
        // and the sink is never expanded.
        // Augmentations in other components therefore only delay this component.
        let mut old: Vec<_> = edges.iter().map(|&i| pairs[i].old).collect();
        let mut new: Vec<_> = edges.iter().map(|&i| pairs[i].new).collect();
        old.sort_unstable();
        old.dedup();
        new.sort_unstable();
        new.dedup();
        solve_component(mass, pairs, edges, &old, &new, unmatched_cost);
    }
}

#[derive(Clone, Copy)]
struct Mass<'a> {
    old: &'a [usize],
    new: &'a [usize],
}

impl Mass<'_> {
    fn capacity(self, pair: &Pair) -> usize {
        self.old[pair.old].min(self.new[pair.new])
    }
}

fn solve_component(
    mass: Mass<'_>,
    pairs: &mut [Pair],
    edges: &[usize],
    old: &[usize],
    new: &[usize],
    unmatched_cost: i64,
) {
    let new_start = old.len();
    let source = new_start + new.len();
    let sink = source + 1;
    let mut graph: Vec<Vec<Arc>> = (0..=sink).map(|_| Vec::new()).collect();

    let arcs: Vec<_> = edges
        .iter()
        .map(|&i| {
            let pair = &pairs[i];
            let from = old.binary_search(&pair.old).unwrap();
            let to = new_start + new.binary_search(&pair.new).unwrap();
            let index = graph[from].len();
            add_arc(
                &mut graph,
                from,
                to,
                mass.capacity(pair),
                pair.cost - unmatched_cost,
            );
            (from, index)
        })
        .collect();
    for (node, &index) in old.iter().enumerate() {
        if !graph[node].is_empty() {
            add_arc(&mut graph, source, node, mass.old[index], 0);
        }
    }
    for (node, &index) in new.iter().enumerate() {
        if !graph[new_start + node].is_empty() {
            add_arc(&mut graph, new_start + node, sink, mass.new[index], 0);
        }
    }

    // Residual reverse arcs let a later path reroute earlier flow. After each cheapest
    // augmentation the flow is optimal for its current mass. Stop at zero marginal saving.
    while let Some(path) = saving_path(&graph, source, sink) {
        let amount = path
            .iter()
            .map(|&(from, index)| graph[from][index].capacity)
            .min()
            .expect("a path between distinct vertices has an arc");
        for (from, index) in path {
            let arc = &mut graph[from][index];
            arc.capacity -= amount;
            let (to, reverse) = (arc.to, arc.reverse);
            graph[to][reverse].capacity += amount;
        }
    }

    for (&edge, (from, index)) in edges.iter().zip(arcs) {
        let arc = &graph[from][index];
        pairs[edge].flow = graph[arc.to][arc.reverse].capacity;
    }
}

struct DisjointSets {
    parent: Vec<usize>,
    size: Vec<usize>,
}

impl DisjointSets {
    fn new(count: usize) -> Self {
        Self {
            parent: (0..count).collect(),
            size: vec![1; count],
        }
    }

    fn root(&mut self, mut node: usize) -> usize {
        while self.parent[node] != node {
            self.parent[node] = self.parent[self.parent[node]];
            node = self.parent[node];
        }
        node
    }

    fn join(&mut self, a: usize, b: usize) {
        let (mut a, mut b) = (self.root(a), self.root(b));
        if a == b {
            return;
        }
        if self.size[a] < self.size[b] {
            std::mem::swap(&mut a, &mut b);
        }
        self.parent[b] = a;
        self.size[a] += self.size[b];
    }
}

fn add_arc(graph: &mut [Vec<Arc>], from: usize, to: usize, capacity: usize, cost: i64) {
    let forward = graph[from].len();
    let reverse = graph[to].len();
    graph[from].push(Arc {
        to,
        reverse,
        capacity,
        cost,
    });
    graph[to].push(Arc {
        to: from,
        reverse: forward,
        capacity: 0,
        cost: -cost,
    });
}

fn saving_path(graph: &[Vec<Arc>], source: usize, sink: usize) -> Option<Vec<(usize, usize)>> {
    let mut distance = vec![i64::MAX; graph.len()];
    let mut previous = vec![None; graph.len()];
    let mut queued = vec![false; graph.len()];
    let mut queue = VecDeque::from([source]);
    distance[source] = 0;
    queued[source] = true;
    while let Some(from) = queue.pop_front() {
        queued[from] = false;
        if from == sink {
            continue;
        }
        for (index, arc) in graph[from].iter().enumerate() {
            let cost = distance[from] + arc.cost;
            if arc.capacity == 0 || cost >= distance[arc.to] {
                continue;
            }
            distance[arc.to] = cost;
            previous[arc.to] = Some((from, index));
            if !queued[arc.to] {
                queue.push_back(arc.to);
                queued[arc.to] = true;
            }
        }
    }

    if distance[sink] >= 0 {
        return None;
    }
    let mut path = Vec::new();
    let mut to = sink;
    while let Some((from, index)) = previous[to] {
        path.push((from, index));
        to = from;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_preserves_every_edge_flow_in_tied_residual_networks() {
        use crate::performance::{with_legacy, Rng};

        let mut rng = Rng(0x681c_713d_22ef_49ac);
        for case in 0..512 {
            let old: Vec<_> = (0..12).map(|_| 1 + rng.next(8)).collect();
            let new: Vec<_> = (0..12).map(|_| 1 + rng.next(8)).collect();
            let mut edges = Vec::new();
            for a in 0..old.len() {
                for b in 0..new.len() {
                    if (a % 3 == b % 3 || case % 7 == 0) && rng.next(3) != 0 {
                        edges.push((a, b, rng.next(5) as i64));
                    }
                }
            }
            for i in (1..edges.len()).rev() {
                edges.swap(i, rng.next(i + 1));
            }
            let run = || {
                let mut pairs: Vec<_> = edges
                    .iter()
                    .map(|&(a, b, cost)| Pair::new(a, b, cost, cost))
                    .collect();
                solve(&old, &new, &mut pairs, 4, |pair| {
                    (pair.old + pair.new + case) % 5 != 0
                });
                pairs.into_iter().map(|pair| pair.flow).collect::<Vec<_>>()
            };
            assert_eq!(run(), with_legacy(run), "case {case}");
        }
    }

    #[test]
    fn reroutes_a_locally_cheaper_edge_and_leaves_unrelated_mass_unmatched() {
        let mut pairs = [
            Pair::new(0, 0, 0, 0),
            Pair::new(0, 1, 2, 2),
            Pair::new(1, 0, 2, 2),
            Pair::new(1, 1, 9, 9),
        ];
        solve(&[3, 3, 5], &[3, 3, 7], &mut pairs, 8, |_| true);
        assert_eq!(pairs.map(|pair| pair.flow), [0, 3, 3, 0]);
    }
}
