//! The pure core of skim: computation with no filesystem, process, network or database (the one host read is the
//! process time zone, for JS Date.toString). The host crate (skim) owns those and depends on this one; nothing here
//! depends on it.
#![allow(
    clippy::module_inception,
    clippy::type_complexity,
    clippy::wrong_self_convention
)]

pub mod js;
pub mod jsre;
pub mod merkle;
pub mod model;
pub mod output;
pub mod sort;
pub mod yaml;
