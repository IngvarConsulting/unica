//! Authenticated local daemon transport and process identity.
pub mod client_v5;
pub mod identity;
pub mod legacy_fence;
pub mod lsp_lane;
mod process_command;
pub mod protocol_v5;
pub mod retained_archive;
pub mod state_collection;
mod task_observation;
pub mod transport;
