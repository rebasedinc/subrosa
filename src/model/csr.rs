//! Immutable graphs in compressed sparse row form.

use std::fmt;

use super::{BitSet, Id};

/// Adjacency lists for nodes `0..len`. Each list of targets is sorted and free of duplicates.
pub struct Csr<T> {
    offsets: Vec<u32>,
    targets: Vec<Id<T>>,
}

impl<T> Csr<T> {
    /// Builds adjacency for `node_count` nodes from `(source, target)` edges.
    ///
    /// Runs in O(nodes + edges log degree).
    ///
    /// # Panics
    ///
    /// Panics if an edge names a node at or beyond `node_count`, or if there
    /// are more than `u32::MAX` edges.
    pub fn from_edges(node_count: usize, edges: &[(Id<T>, Id<T>)]) -> Self {
        Self::collect(node_count, edges.iter().copied())
    }

    /// Count and place edges directly from the producer. Reversed unit inputs already arrive in target order.
    pub(crate) fn collect(node_count: usize, edges: impl Iterator<Item = (Id<T>, Id<T>)> + Clone) -> Self {
        let mut counts = vec![0u32; node_count + 1];
        let mut previous = 0;
        let mut ordered = true;
        for (source, target) in edges.clone() {
            ordered &= previous <= target.raw();
            previous = target.raw();
            assert!(
                source.index() < node_count && target.index() < node_count,
                "edge {source:?} -> {target:?} is outside a graph of {node_count} nodes"
            );
            let count = &mut counts[source.index() + 1];
            *count = count.checked_add(1).expect("a graph holds at most u32::MAX edges");
        }
        for index in 1..counts.len() {
            counts[index] = counts[index]
                .checked_add(counts[index - 1])
                .expect("a graph holds at most u32::MAX edges");
        }
        let mut targets = vec![Id::from_raw(0); counts[node_count] as usize];
        for (source, target) in edges {
            let slot = &mut counts[source.index()];
            targets[*slot as usize] = target;
            *slot += 1;
        }
        // Each count is now the end of its node. `write` never exceeds the edge count, which fits in u32.
        let (mut write, mut start) = (0u32, 0);
        for count in &mut counts[..node_count] {
            let end = *count as usize;
            *count = write;
            if !ordered {
                targets[start..end].sort_unstable();
            }
            let mut previous = None;
            for read in start..end {
                if previous != Some(targets[read]) {
                    previous = Some(targets[read]);
                    targets[write as usize] = targets[read];
                    write += 1;
                }
            }
            start = end;
        }
        counts[node_count] = write;
        targets.truncate(write as usize);
        targets.shrink_to_fit();
        Self {
            offsets: counts,
            targets,
        }
    }

    /// The number of nodes.
    pub fn node_count(&self) -> usize {
        self.offsets.len() - 1
    }

    /// The sorted targets of `node`.
    ///
    /// # Panics
    ///
    /// Panics if `node` is not in the graph.
    pub fn targets(&self, node: Id<T>) -> &[Id<T>] {
        let start = self.offsets[node.index()] as usize;
        let end = self.offsets[node.index() + 1] as usize;
        &self.targets[start..end]
    }

    /// Every node ID in order.
    pub fn nodes(&self) -> impl ExactSizeIterator<Item = Id<T>> + Clone + use<T> {
        Id::range(self.node_count())
    }

    /// The same graph with every edge reversed.
    pub fn transpose(&self) -> Self {
        let edges = self
            .nodes()
            .flat_map(|source| self.targets(source).iter().map(move |&target| (target, source)));
        Self::collect(self.node_count(), edges)
    }

    /// Every node reachable from `roots` by following edges, roots included.
    ///
    /// # Panics
    ///
    /// Panics if a root is not in the graph.
    pub fn reachable(&self, roots: impl IntoIterator<Item = Id<T>>) -> BitSet<T> {
        let mut seen = BitSet::new(self.node_count());
        let mut stack: Vec<Id<T>> = Vec::new();
        for root in roots {
            if seen.insert(root) {
                stack.push(root);
            }
        }
        while let Some(node) = stack.pop() {
            for &target in self.targets(node) {
                if seen.insert(target) {
                    stack.push(target);
                }
            }
        }
        seen
    }
}

impl<T> Clone for Csr<T> {
    fn clone(&self) -> Self {
        Self {
            offsets: self.offsets.clone(),
            targets: self.targets.clone(),
        }
    }
}

impl<T> fmt::Debug for Csr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.nodes().map(|node| {
                (
                    node.raw(),
                    self.targets(node).iter().map(|id| id.raw()).collect::<Vec<_>>(),
                )
            }))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    use super::{super::seeded::Rng, *};

    struct Node;

    fn id(raw: u32) -> Id<Node> {
        Id::from_raw(raw)
    }

    fn raw(ids: &[Id<Node>]) -> Vec<u32> {
        ids.iter().map(|id| id.raw()).collect()
    }

    fn edges(pairs: &[(u32, u32)]) -> Vec<(Id<Node>, Id<Node>)> {
        pairs.iter().map(|&(a, b)| (id(a), id(b))).collect()
    }

    /// Adjacency as a map from every node to its distinct targets.
    type Model = BTreeMap<u32, BTreeSet<u32>>;

    fn model(node_count: u32, pairs: &[(u32, u32)]) -> Model {
        let mut model: Model = (0..node_count).map(|node| (node, BTreeSet::new())).collect();
        for &(source, target) in pairs {
            model.entry(source).or_default().insert(target);
        }
        model
    }

    /// Each node's targets exactly as stored, so duplicates and order show.
    fn lists(csr: &Csr<Node>) -> BTreeMap<u32, Vec<u32>> {
        csr.nodes().map(|node| (node.raw(), raw(csr.targets(node)))).collect()
    }

    fn sorted(model: &Model) -> BTreeMap<u32, Vec<u32>> {
        model
            .iter()
            .map(|(&node, targets)| (node, targets.iter().copied().collect()))
            .collect()
    }

    fn breadth_first(model: &Model, roots: &[u32]) -> BTreeSet<u32> {
        let mut seen: BTreeSet<u32> = roots.iter().copied().collect();
        let mut queue: VecDeque<u32> = seen.iter().copied().collect();
        while let Some(node) = queue.pop_front() {
            for &target in &model[&node] {
                if seen.insert(target) {
                    queue.push_back(target);
                }
            }
        }
        seen
    }

    /// Contract: `from_edges` keeps the sorted, distinct targets of each node. `transpose` holds exactly the
    /// reversed edges. `reachable` gives each node that the roots reach, roots included. Catches offsets
    /// that start late for nodes without edges, a dedup that keeps equal neighbors, and a transpose that drops
    /// self-loops. Oracle: a map-of-sets model and a breadth-first search over it, on 1,000 seeded graphs of 0 to 64
    /// nodes with duplicates, self-loops, and isolated nodes, from up to four roots.
    #[test]
    fn graphs_match_a_set_model() {
        for seed in 0..1_000 {
            let mut rng = Rng::new(seed);
            let node_count = u32::try_from(rng.below(65)).unwrap();
            let (edge_count, root_count) = if node_count == 0 {
                (0, 0)
            } else {
                (rng.below(257), rng.below(5))
            };
            let mut node = || u32::try_from(rng.below(node_count as usize)).unwrap();
            let pairs: Vec<(u32, u32)> = (0..edge_count).map(|_| (node(), node())).collect();
            let roots: Vec<u32> = (0..root_count).map(|_| node()).collect();
            let forward = model(node_count, &pairs);
            let reversed: Vec<(u32, u32)> = pairs.iter().map(|&(source, target)| (target, source)).collect();
            let reverse = model(node_count, &reversed);

            let csr = Csr::from_edges(node_count as usize, &edges(&pairs));
            assert_eq!(lists(&csr), sorted(&forward), "seed {seed}: targets");
            assert_eq!(lists(&csr.transpose()), sorted(&reverse), "seed {seed}: transpose");
            let reversed = csr.transpose();
            for (csr, model) in [(&csr, &forward), (&reversed, &reverse)] {
                let reached: BTreeSet<u32> = csr
                    .reachable(roots.iter().map(|&root| id(root)))
                    .iter()
                    .map(Id::raw)
                    .collect();
                assert_eq!(
                    reached,
                    breadth_first(model, &roots),
                    "seed {seed}: reachable from {roots:?}"
                );
            }
        }
    }
}
