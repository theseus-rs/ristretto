//! Criterion microbenchmarks for `ristretto_gc` (TLAB allocation, `GlobalRoots` clone/drop churn,
//! young/full collection cycles over live graphs, and weak-reference clearing).
#![allow(unsafe_code)]
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast rather than timing failed GC operations"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use ristretto_gc::{Configuration, GarbageCollector, Gc, Trace};
use std::hint::black_box;
use std::time::Duration;

#[derive(Debug)]
struct Node {
    value: u64,
    next: Option<Gc<Self>>,
}

// SAFETY: `Node::trace` visits every owned `Gc` field (`self.next`).
unsafe impl Trace for Node {
    fn trace(&self, collector: &GarbageCollector) {
        if let Some(next) = &self.next {
            next.trace(collector);
        }
    }
}

fn bench_gc(criterion: &mut Criterion) {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .max_heap_bytes(128 * 1024 * 1024)
            .allocation_threshold(16 * 1024 * 1024)
            .threads(2)
            .build(),
    );

    let mut alloc_group = criterion.benchmark_group("ristretto_gc/allocation");
    alloc_group.bench_function("gc_new_small_scalar", |b| {
        b.iter(|| {
            let item = Gc::new(&gc, black_box(42u64));
            black_box(**item)
        });
    });

    alloc_group.bench_function("gc_new_linked_16", |b| {
        b.iter(|| {
            let mut head: Option<Gc<Node>> = None;
            for i in 0..16u64 {
                head = Some(
                    Gc::new(
                        &gc,
                        Node {
                            value: i,
                            next: head,
                        },
                    )
                    .into_rooted(),
                );
            }
            black_box(head.as_ref().map_or(0, |n| n.value))
        });
    });

    let root = Gc::new(&gc, 99u64);
    alloc_group.bench_function("global_root_clone_drop", |b| {
        b.iter(|| {
            let cloned = root.clone();
            black_box(**cloned);
        });
    });
    drop(root);
    alloc_group.finish();

    // Collection cycles with a steady 4,096-node retained live graph + garbage churn.
    let mut collect_group = criterion.benchmark_group("ristretto_gc/collection");
    collect_group.sample_size(15);

    let mut live_graph = Vec::with_capacity(4_096);
    for i in 0..4_096u64 {
        live_graph.push(Gc::new(
            &gc,
            Node {
                value: i,
                next: None,
            },
        ));
    }

    collect_group.bench_function("collect_young_4k_live", |b| {
        b.iter(|| {
            for i in 0..256u64 {
                let _ = black_box(Gc::new(&gc, i));
            }
            gc.collect_young();
        });
    });

    collect_group.bench_function("collect_full_4k_live", |b| {
        b.iter(|| {
            for i in 0..256u64 {
                let _ = black_box(Gc::new(&gc, i));
            }
            gc.collect_full().expect("full collection");
        });
    });

    drop(live_graph);
    collect_group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(25)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_gc
}
criterion_main!(benches);
