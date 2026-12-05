//! Java Debug Wire Protocol (JDWP) protocol codec, ID registry, event request manager, and
//! in-process debugger agent.

#[cfg(not(target_family = "wasm"))]
mod agent;
#[cfg(not(target_family = "wasm"))]
mod commands;
pub(crate) mod events;
pub(crate) mod ids;
pub mod protocol;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod transport;

#[cfg(not(target_family = "wasm"))]
pub(crate) use agent::start_agent;
