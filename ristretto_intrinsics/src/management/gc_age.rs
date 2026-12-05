//! Shared implementation for `sun.misc.GC.maxObjectInspectionAge` and
//! `sun.rmi.transport.GC.maxObjectInspectionAge`.

use ristretto_classloader::Value;
use ristretto_types::{Result, Thread, VM};

/// Returns milliseconds elapsed since the most recent full GC (or since VM start).
pub(crate) fn max_object_inspection_age<T: Thread + 'static>(thread: &T) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let age_ms = vm
        .garbage_collector()
        .millis_since_last_full_collection(vm.metrics().started_at());
    let age_ms = i64::try_from(age_ms).unwrap_or(i64::MAX);
    Ok(Some(Value::Long(age_ms)))
}
