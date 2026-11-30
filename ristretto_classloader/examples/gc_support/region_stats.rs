//! Physical backing and relocation observations shared by the workload drivers.
use ristretto_gc::region::RegionStatistics;

pub fn snapshot(value: RegionStatistics) -> serde_json::Value {
    serde_json::json!({
        "committed_bytes": value.committed_bytes,
        "occupied_bytes": value.occupied_bytes,
        "live_bytes": value.live_bytes,
        "free_bytes": value.free_bytes,
        "regions": value.regions,
        "evacuating_regions": value.evacuating_regions,
        "relocations": value.relocations,
        "relocated_objects": value.relocated_objects,
        "relocated_bytes": value.relocated_bytes,
        "regions_reclaimed": value.regions_reclaimed,
    })
}
