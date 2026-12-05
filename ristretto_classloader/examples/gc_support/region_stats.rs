//! Placeholder physical region stats snapshot retained for report schema compatibility.

pub fn empty_snapshot() -> serde_json::Value {
    serde_json::json!({
        "committed_bytes": 0usize,
        "occupied_bytes": 0usize,
        "live_bytes": 0usize,
        "free_bytes": 0usize,
        "regions": 0usize,
        "evacuating_regions": 0usize,
        "relocations": 0u64,
        "relocated_objects": 0u64,
        "relocated_bytes": 0u64,
        "regions_reclaimed": 0u64,
    })
}
