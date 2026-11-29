use std::collections::VecDeque;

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
    let new_start = old_mass.len();
    let source = new_start + new_mass.len();
    let sink = source + 1;
    let mut graph: Vec<Vec<Arc>> = (0..=sink).map(|_| Vec::new()).collect();

    let arcs: Vec<_> = pairs
        .iter()
        .map(|pair| {
            (pair.cost < unmatched_cost && eligible(pair)).then(|| {
                let from = pair.old;
                let to = new_start + pair.new;
                let index = graph[from].len();
                let capacity = old_mass[pair.old].min(new_mass[pair.new]);
                add_arc(&mut graph, from, to, capacity, pair.cost - unmatched_cost);
                (from, index)
            })
        })
        .collect();
    for (index, &mass) in old_mass.iter().enumerate() {
        if !graph[index].is_empty() {
            add_arc(&mut graph, source, index, mass, 0);
        }
    }
    for (index, &mass) in new_mass.iter().enumerate() {
        if !graph[new_start + index].is_empty() {
            add_arc(&mut graph, new_start + index, sink, mass, 0);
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

    for (pair, arc) in pairs.iter_mut().zip(arcs) {
        if let Some((from, index)) = arc {
            let arc = &graph[from][index];
            pair.flow = graph[arc.to][arc.reverse].capacity;
        }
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
