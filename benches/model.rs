//! Micro-benchmarks for `model/`. Run them through `cargo xtask bench micro`, which records the JSON lines this prints.
//! Each benchmark runs in batches until one batch takes at least 20 ms. Then it times 15 batches and reports the
//! fastest, the median, and the slowest, in nanoseconds per iteration. The run checks each measured result once before
//! it times it, so a fast wrong answer fails the run.

use std::{hint::black_box, time::Instant};

use subrosa::{
    format::json::Writer,
    model::{BitSet, Csr, Id, Interner},
    sys::rt::Runtime,
};

struct Node;

fn bench(name: &str, mut body: impl FnMut()) {
    let mut iterations = 1u64;
    loop {
        let started = Instant::now();
        for _ in 0..iterations {
            body();
        }
        if started.elapsed().as_millis() >= 20 {
            break;
        }
        iterations *= 2;
    }
    let mut batches: Vec<f64> = (0..15)
        .map(|_| {
            let started = Instant::now();
            for _ in 0..iterations {
                body();
            }
            started.elapsed().as_nanos() as f64 / iterations as f64
        })
        .collect();
    batches.sort_by(f64::total_cmp);
    let tenth = |ns: f64| (ns * 10.0).round() / 10.0;
    let mut w = Writer::new();
    w.object_start();
    w.key("type");
    w.string("micro");
    w.key("name");
    w.string(name);
    for (key, ns) in [
        ("min_ns", batches[0]),
        ("median_ns", batches[7]),
        ("max_ns", batches[14]),
    ] {
        w.key(key);
        w.f64(tenth(ns)).expect("benchmark times are finite");
    }
    w.key("iterations");
    w.u64(iterations);
    // Set by `cargo xtask bench micro`, so each record names the compiler
    // that built it.
    w.key("rustc");
    match std::env::var("SUBROSA_BENCH_RUSTC") {
        Ok(commit) => w.string(&commit),
        Err(_) => w.null(),
    }
    w.object_end();
    println!("{}", w.finish());
}

/// A graph shaped like a large workspace: each node depends on a few recent
/// nodes and occasionally a shared hub.
fn workspace_edges(nodes: u32) -> Vec<(Id<Node>, Id<Node>)> {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut edges = Vec::new();
    for node in 1..nodes {
        for _ in 0..4 {
            let target = if next() % 4 == 0 {
                next() % u64::from(node.min(20))
            } else {
                u64::from(node) - 1 - next() % u64::from(node.min(20))
            };
            edges.push((Id::from_raw(node), Id::from_raw(u32::try_from(target).unwrap_or(0))));
        }
    }
    edges
}

fn main() {
    let names: Vec<String> = (0..10_000).map(|n| format!("crate-name-{n}")).collect();
    let graph = Runtime::new()
        .expect("a runtime")
        .run(async |runtime| runtime.graph().clone());
    bench("interner/build-10k", || {
        let mut interner = Interner::new(&graph);
        for name in &names {
            black_box(interner.intern_str(name).expect("10,000 names fit"));
        }
    });
    let mut interner = Interner::new(&graph);
    for name in &names {
        interner.intern_str(name).expect("10,000 names fit");
    }
    for (index, name) in names.iter().enumerate() {
        assert_eq!(interner.get(name.as_bytes()).map(|sym| sym.raw() as usize), Some(index));
    }
    // Hashing and probing only: the row for the in-memory hasher decision.
    bench("interner/lookup-10k-existing", || {
        for name in &names {
            black_box(interner.get(name.as_bytes()));
        }
    });

    let mut a: BitSet<Node> = BitSet::new(10_000);
    let mut b: BitSet<Node> = BitSet::new(10_000);
    for n in (0..10_000).step_by(3) {
        a.insert(Id::from_raw(n));
    }
    for n in (0..10_000).step_by(7) {
        b.insert(Id::from_raw(n));
    }
    // Multiples of 3 (3,334) plus multiples of 7 (1,429) minus multiples of
    // 21 (477), all below 10,000 and counting 0.
    let mut union = a.clone();
    union.union_with(&b);
    assert_eq!(union.len(), 4_286, "union of multiples of 3 and of 7");
    // Clone, then union: one affected-set step. The barrier takes the set too, so its words stay observable.
    bench("bitset/union-10k", || {
        let mut c = a.clone();
        black_box((c.union_with(&b), c));
    });
    assert_eq!(a.iter().count(), 3_334, "multiples of 3 below 10,000");
    bench("bitset/iterate-10k", || {
        black_box(a.iter().count());
    });

    let edges = workspace_edges(10_000);
    bench("csr/build-10k-nodes-40k-edges", || {
        black_box(Csr::from_edges(10_000, &edges));
    });
    let reverse = Csr::from_edges(10_000, &edges).transpose();
    // Every node reaches node 0 through edges to earlier nodes, so the
    // closure of its dependents is the whole graph (overview §4.4).
    assert_eq!(reverse.reachable([Id::from_raw(0)]).len(), 10_000, "full closure");
    bench("csr/affected-closure-10k", || {
        black_box(reverse.reachable([Id::from_raw(0)]).len());
    });
}
