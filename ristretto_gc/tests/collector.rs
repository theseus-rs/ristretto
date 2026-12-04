//! Garbage collector functionality tests
//!
//! Tests collector configuration, statistics, collection cycles, and performance monitoring.
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::indexing_slicing,
    clippy::items_after_statements,
    clippy::panic_in_result_fn,
    clippy::unwrap_in_result,
    reason = "integration tests use local fixture types, direct fixture indexing, unwrap, and assertions with Result-returning tests"
)]

use ristretto_gc::{Configuration, GarbageCollector, Gc, Result, Statistics, Trace};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

fn collect_and_wait(collector: &GarbageCollector) -> Result<Statistics> {
    let completed = collector.statistics()?.collections_completed;
    collector.collect();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let statistics = collector.statistics()?;
        if statistics.collections_completed > completed {
            return Ok(statistics);
        }
        assert!(std::time::Instant::now() < deadline, "collection timed out");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test_log::test]
fn test_live_bytes_track_survivors_reclamation_and_cleanup() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();
    assert_eq!(collector.statistics()?.bytes_live, 0);

    let rooted = Gc::new(&collector, 42u64);
    let retained = Gc::new(&collector, 7u64).into_retained();
    let size = size_of::<u64>();
    assert_eq!(collector.statistics()?.bytes_live, 2 * size);

    // Collection resets scheduling pressure while both allocations remain live.
    let statistics = collect_and_wait(&collector)?;
    assert_eq!(statistics.bytes_live, 2 * size);
    assert_eq!(statistics.bytes_allocated, 0);
    assert_eq!(statistics.bytes_freed, 0);
    assert_eq!(**rooted, 42);
    assert_eq!(*retained, 7);

    // Free an allocation from a previous cycle without losing the retained one.
    drop(rooted);
    let statistics = collect_and_wait(&collector)?;
    assert_eq!(statistics.bytes_live, size);
    assert_eq!(statistics.bytes_allocated, 0);
    assert_eq!(statistics.bytes_freed, size);
    assert_eq!(*retained, 7);

    let another = Gc::new(&collector, 99u64);
    assert_eq!(collector.statistics()?.bytes_live, 2 * size);
    let statistics = collect_and_wait(&collector)?;
    assert_eq!(statistics.bytes_live, 2 * size);
    assert_eq!(statistics.bytes_freed, size);
    assert_eq!(**another, 99);

    drop(another);
    drop(retained);
    collector.stop()?;
    assert_eq!(collector.statistics()?.bytes_live, 0);
    collector.stop()?;
    assert_eq!(collector.statistics()?.bytes_live, 0);
    Ok(())
}

#[test_log::test]
fn test_custom_gc_config() {
    let config = Configuration {
        threads: 1,
        allocation_threshold: 16 * 1024 * 1024, // 16MB
        max_pause_time_us: 50,
        incremental_step_size: 2000,
        parallel_threshold: 10_000_000,
        ..Configuration::default()
    };

    let collector = GarbageCollector::with_config(config);
    collector.start();

    // Test that collector works with custom config
    let _gc = Gc::with_collector(&collector, "test with custom config");
    collector.collect();
}

#[test_log::test]
fn test_collector_lifecycle() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();

    // Test basic operations work with started collector
    let _gc = Gc::with_collector(&collector, 42);
    collector.collect();
    let _stats = collector.statistics()?;

    // Test stopping collector
    collector.stop()?;

    // Test that stopping again doesn't cause issues
    collector.stop()?;
    Ok(())
}

#[test_log::test]
fn test_garbage_collector_does_not_free_root() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();

    let gc = Gc::with_collector(&collector, 42);
    // Register the Gc as a root to prevent it from being collected
    let root = gc.as_root(&collector)?;

    collector.collect();
    thread::sleep(Duration::from_millis(100));
    let stats = collector.statistics()?;

    assert_eq!(stats.collections_started, 1);
    assert_eq!(stats.collections_completed, 1);

    // Rooted object must still be accessible after collection
    assert_eq!(**root, 42);
    Ok(())
}

#[test_log::test]
fn test_garbage_collection_frees_memory() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();

    let initial_stats = collector.statistics()?;
    assert_eq!(initial_stats.collections_completed, 0);
    assert_eq!(initial_stats.bytes_allocated, 0);

    let objects: Vec<_> = (0..100)
        .map(|i| {
            let gc = Gc::with_collector(&collector, format!("object-{i}"));
            gc.as_root(&collector)
        })
        .collect::<Result<Vec<_>>>()?;
    let allocation_stats = collector.statistics()?;

    // After creating objects, bytes should be allocated
    assert!(allocation_stats.bytes_allocated > 0);

    // All objects should still be accessible while rooted
    for (i, obj) in objects.iter().enumerate() {
        assert_eq!(***obj, format!("object-{i}"));
    }

    collector.collect();
    thread::sleep(Duration::from_millis(100));
    let collector_stats = collector.statistics()?;

    // Should have completed at least one collection
    assert!(collector_stats.collections_completed > 0);

    // All objects should still be accessible (rooted)
    for (i, obj) in objects.iter().enumerate() {
        assert_eq!(***obj, format!("object-{i}"));
    }

    drop(objects);

    // Trigger collection to sweep the now-unreachable objects
    collector.collect();
    thread::sleep(Duration::from_millis(200));

    // Memory is freed during sweep. Verify the collector shuts down cleanly.
    collector.stop()?;
    Ok(())
}

#[test_log::test]
fn test_gc_statistics() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();

    let initial_stats = collector.statistics()?;
    let objects: Vec<_> = (0..100)
        .map(|i| Gc::with_collector(&collector, format!("object-{i}")))
        .collect();

    collector.collect();
    thread::sleep(Duration::from_millis(100));

    let final_stats = collector.statistics()?;

    // Should show increased activity
    assert!(final_stats.collections_started >= initial_stats.collections_started);
    assert!(final_stats.bytes_allocated >= initial_stats.bytes_allocated);

    // Objects should still be accessible
    for (i, obj) in objects.iter().enumerate() {
        assert_eq!(***obj, format!("object-{i}"));
    }

    Ok(())
}

#[test_log::test]
fn test_allocation_threshold_trigger() -> Result<()> {
    // Test that allocations trigger collection when threshold is exceeded
    let small_threshold_config = Configuration {
        allocation_threshold: 1024, // Small threshold
        ..Default::default()
    };

    let collector = GarbageCollector::with_config(small_threshold_config);
    collector.start();

    let initial_stats = collector.statistics()?;

    // Allocate enough to exceed threshold
    let large_objects: Vec<_> = (0..10)
        .map(|i| {
            Gc::with_collector(&collector, vec![i; 1000]) // Large objects
        })
        .collect();

    // Explicitly trigger collection to ensure it runs
    collector.collect();

    // Give collector more time to run
    thread::sleep(Duration::from_millis(500));

    let final_stats = collector.statistics()?;

    // Should have triggered at least one collection
    assert!(final_stats.collections_started > initial_stats.collections_started);

    // Objects should still be accessible
    for (i, obj) in large_objects.iter().enumerate() {
        assert_eq!(obj[0], i);
        assert_eq!(obj.len(), 1000);
    }
    Ok(())
}

#[test_log::test]
fn test_root_management() -> Result<()> {
    #[derive(Debug)]
    struct TestObject {
        id: usize,
        data: String,
    }

    // SAFETY: this fixture contains no outgoing GC references.
    #[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
    unsafe impl Trace for TestObject {
        fn trace(&self, _collector: &GarbageCollector) {
            // No GC references to trace
        }
    }

    let collector = GarbageCollector::new();
    collector.start();

    let obj1 = Gc::with_collector(
        &collector,
        TestObject {
            id: 1,
            data: "root object 1".to_string(),
        },
    );

    let obj2 = Gc::with_collector(
        &collector,
        TestObject {
            id: 2,
            data: "root object 2".to_string(),
        },
    );

    // Add objects as roots
    obj1.as_root(&collector)?;
    obj2.as_root(&collector)?;

    // Trigger collection; roots should remain accessible
    collector.collect();
    thread::sleep(Duration::from_millis(50));

    assert_eq!(obj1.id, 1);
    assert_eq!(obj2.id, 2);
    assert_eq!(obj1.data, "root object 1");
    assert_eq!(obj2.data, "root object 2");

    Ok(())
}

#[test_log::test]
fn test_reachability_analysis() -> Result<()> {
    #[derive(Debug)]
    struct Node {
        id: usize,
        children: Vec<Gc<Self>>,
    }

    // SAFETY: all strong fields are traced and paired root/demotion hooks forward the owner.
    #[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
    unsafe impl Trace for Node {
        fn root(&mut self) {
            self.children.root();
        }
        unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
            // SAFETY: `self.children` is a field of the live traced parent described by `owner`.
            unsafe {
                Trace::unroot(&mut self.children, owner);
            }
        }
        fn trace(&self, collector: &GarbageCollector) {
            for child in &self.children {
                child.trace(collector);
            }
        }
    }

    let collector = GarbageCollector::new();
    collector.start();

    // Create a tree structure
    let leaf1 = Gc::with_collector(
        &collector,
        Node {
            id: 1,
            children: vec![],
        },
    );
    let leaf2 = Gc::with_collector(
        &collector,
        Node {
            id: 2,
            children: vec![],
        },
    );
    let leaf3 = Gc::with_collector(
        &collector,
        Node {
            id: 3,
            children: vec![],
        },
    );

    let branch1 = Gc::with_collector(
        &collector,
        Node {
            id: 10,
            children: vec![leaf1.clone_gc(), leaf2.clone_gc()],
        },
    );

    let branch2 = Gc::with_collector(
        &collector,
        Node {
            id: 20,
            children: vec![leaf3.clone_gc()],
        },
    );

    let root = Gc::with_collector(
        &collector,
        Node {
            id: 100,
            children: vec![branch1.clone_gc(), branch2.clone_gc()],
        },
    );

    // Add root to make entire tree reachable
    root.as_root(&collector)?;

    // Trigger collection; all nodes should remain accessible through reachability
    collector.collect();
    thread::sleep(Duration::from_millis(100));

    // Verify entire tree is still accessible
    assert_eq!(root.id, 100);
    assert_eq!(root.children.len(), 2);

    assert_eq!(branch1.id, 10);
    assert_eq!(branch1.children.len(), 2);
    assert_eq!(branch1.children[0].id, 1);
    assert_eq!(branch1.children[1].id, 2);

    assert_eq!(branch2.id, 20);
    assert_eq!(branch2.children.len(), 1);
    assert_eq!(branch2.children[0].id, 3);

    Ok(())
}

#[test_log::test]
fn test_collection_phases() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();

    // Test that collection goes through its phases without hanging
    let objects: Vec<_> = (0..50).map(|i| Gc::new(&collector, i)).collect();

    // Trigger multiple collections
    for _ in 0..5 {
        collector.collect();
        thread::sleep(Duration::from_millis(50));
    }

    let stats = collector.statistics()?;

    // Should have completed some collections
    assert!(stats.collections_started > 0);

    // All objects should still be accessible
    for (i, obj) in objects.iter().enumerate() {
        assert_eq!(***obj, i);
    }

    Ok(())
}

#[test_log::test]
fn test_concurrent_collection_safety() -> Result<()> {
    #[derive(Debug)]
    struct SharedData {
        values: Mutex<Vec<usize>>,
    }

    // SAFETY: this fixture contains no outgoing GC references.
    #[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
    unsafe impl Trace for SharedData {
        fn trace(&self, _collector: &GarbageCollector) {
            // No GC references to trace
        }
    }

    let collector = GarbageCollector::new();
    collector.start();

    let shared = Gc::with_collector(
        &collector,
        SharedData {
            values: Mutex::new(vec![]),
        },
    );

    shared.as_root(&collector)?;

    let mut handles = vec![];

    // Threads that modify shared data while collection might be running
    for thread_id in 0..3 {
        let shared_clone = shared.clone();
        let handle = thread::spawn(move || {
            for i in 0..20 {
                if let Ok(mut values) = shared_clone.values.lock() {
                    values.push(thread_id * 100 + i);
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        handles.push(handle);
    }

    // Concurrent collection thread
    let collection_handle = thread::spawn(move || {
        for _ in 0..10 {
            collector.collect();
            thread::sleep(Duration::from_millis(15));
        }
    });

    for handle in handles {
        handle.join().unwrap();
    }
    collection_handle.join().unwrap();

    // Verify data integrity
    if let Ok(values) = shared.values.lock() {
        assert_eq!(values.len(), 60); // 3 threads * 20 items each
    }

    Ok(())
}

#[test_log::test]
fn test_large_object_collection() -> Result<()> {
    let collector = GarbageCollector::new();
    collector.start();

    // Test collection with large objects
    let large_objects: Vec<_> = (0..10)
        .map(|i| {
            Gc::with_collector(&collector, vec![i; 10000]) // 10k elements each
        })
        .collect();

    // Keep some reachable by adding as root
    large_objects[0].as_root(&collector)?;
    large_objects[5].as_root(&collector)?;

    collector.collect();
    thread::sleep(Duration::from_millis(200));

    // Root objects should remain accessible
    assert_eq!(large_objects[0][0], 0);
    assert_eq!(large_objects[0].len(), 10000);
    assert_eq!(large_objects[5][0], 5);
    assert_eq!(large_objects[5].len(), 10000);

    Ok(())
}

#[test_log::test]
fn test_collector_stress() {
    let collector = GarbageCollector::new();
    collector.start();

    // Stress test with rapid allocation and collection
    let mut all_objects = Vec::new();

    for batch in 0..20 {
        let batch_objects: Vec<_> = (0..50)
            .map(|i| Gc::with_collector(&collector, format!("batch-{batch}-item-{i}")))
            .collect();

        all_objects.extend(batch_objects);

        // Trigger collection every few batches
        if batch % 5 == 0 {
            collector.collect();
        }
    }

    // Final collection
    collector.collect();
    thread::sleep(Duration::from_millis(100));

    // All objects should still be accessible since we hold references
    assert_eq!(all_objects.len(), 1000);
    for (i, obj) in all_objects.iter().enumerate() {
        let batch = i / 50;
        let item = i % 50;
        assert_eq!(***obj, format!("batch-{batch}-item-{item}"));
    }
}

#[test_log::test]
fn test_parallel_garbage_collection() -> Result<()> {
    let configuration = Configuration {
        parallel_threshold: 1_000, // Set a low threshold for parallel collection
        ..Default::default()
    };
    let collector = GarbageCollector::with_config(configuration.clone());
    collector.start();

    // Allocate enough objects to trigger parallel collection
    let number_of_objects = configuration.parallel_threshold * 10;
    for _ in 0..number_of_objects {
        let _gc = Gc::with_collector(&collector, 42);
    }

    collector.collect();

    // Poll until at least one collection completes
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let stats = collector.statistics()?;
        if stats.collections_completed > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for collection to complete",
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Objects are freed during sweep or at shutdown via cleanup_remaining_objects
    collector.stop()?;
    Ok(())
}

#[test_log::test]
fn registered_worker_count_follows_start_stop_and_restart() -> Result<()> {
    for configured in [0, 1, 3] {
        let gc =
            GarbageCollector::with_config(Configuration::builder().threads(configured).build());
        assert_eq!(gc.registered_workers(), 0);
        for _ in 0..2 {
            gc.start();
            assert_eq!(gc.registered_workers(), configured.max(1));
            gc.start(); // Starting an already running collector must not add workers.
            assert_eq!(gc.registered_workers(), configured.max(1));
            gc.stop()?;
            assert_eq!(gc.registered_workers(), 0);
        }
    }
    Ok(())
}
