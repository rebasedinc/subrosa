//! Planning. Determines requested units, their codegen settings, and their
//! actions.

mod actions;
mod contexts;
mod docs;
mod fetch;
mod persist;
pub(crate) mod profile;
pub(crate) mod shell;
mod units;

#[cfg(feature = "toolchain")]
pub(crate) use actions::clippy_config;
pub use actions::{Artifact, Contract, Key, Need};
pub(crate) use actions::{Dependencies, Lowered};
pub(crate) use contexts::{Compiler, KINDS, declared, enabled, paged, unread_edition};
pub use contexts::{
    Context, Features, Promise, borrowed, contexts, feature_requests, features, minimums, promises, targets,
    unused_feature,
};
pub(crate) use docs::collisions;
pub(crate) use fetch::{Fetched, Locked, acquire, locked};
pub use profile::Codegen;
pub(crate) use units::link_name;
pub(crate) use units::{Ahead, DomainFeatures, FeatureNames, KeptIds, Lto, Plan, doctests};
pub use units::{Cause, Docs, Input, Kept, Listed, Place, ReplacedTest, Request, Role, Unit, Units};

/// Each node after its dependencies, or the nodes of a cycle in path order.
pub(crate) fn dependency_order<'a, E: 'a>(
    count: usize,
    inputs: impl Fn(usize) -> &'a [E],
    target: impl Fn(&E) -> usize,
) -> Result<Vec<usize>, Vec<usize>> {
    // 0: not seen, 1: on the path, 2: placed.
    let mut state = vec![0u8; count];
    let mut order = Vec::with_capacity(count);
    let mut path = Vec::new();
    for start in 0..count {
        if state[start] != 0 {
            continue;
        }
        path.push((start, 0));
        state[start] = 1;
        while let Some(top) = path.last_mut() {
            let slot = top.0;
            if let Some(edge) = inputs(slot).get(top.1) {
                let input = target(edge);
                top.1 += 1;
                match state[input] {
                    0 => {
                        state[input] = 1;
                        path.push((input, 0));
                    }
                    1 => {
                        let from = path.iter().position(|&(slot, _)| slot == input).unwrap_or_default();
                        return Err(path[from..].iter().map(|&(slot, _)| slot).collect());
                    }
                    _ => {}
                }
            } else {
                state[slot] = 2;
                order.push(slot);
                path.pop();
            }
        }
    }
    Ok(order)
}
