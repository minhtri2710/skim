//! Review of a change (src/review).

pub mod change;
pub mod change_radar;
pub mod ci;
pub mod drift;
#[allow(clippy::module_inception)]
pub mod review;

#[cfg(test)]
mod review_tests;
