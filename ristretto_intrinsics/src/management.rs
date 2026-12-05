//! Shared helpers for JMX, management MXBeans, diagnostic commands, agent filesystem checks,
//! and HotSpot `PerfData` instrumentation across JDK 8 through JDK 25.

pub(crate) mod dcmd;
pub(crate) mod flags;
pub(crate) mod fs;
pub(crate) mod gc_age;
pub(crate) mod gc_info;
pub(crate) mod os;
pub(crate) mod perf;
pub(crate) mod state;
