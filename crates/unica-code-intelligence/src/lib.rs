//! Provider-neutral code search and read orchestration.

pub mod candidate_lines;
pub mod completion;
pub mod coordinator;
mod keyword_documentation;
pub mod model;
pub mod name_index;
pub mod symbols;

pub mod source_locations;

pub mod provider_sections;

pub mod current_outline;
