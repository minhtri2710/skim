//! Read commands over the workspace and the index (src/nav).

pub mod compare;
pub mod context;
pub mod deps;
pub mod discover;
pub mod doc;
pub mod files;
pub mod map;
pub mod outline;
pub mod overview;
pub mod regions;
pub mod show;

#[cfg(test)]
pub(crate) mod nav_tests;
