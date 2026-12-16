// A faithful port keeps the reference's module layout and function shapes: these lints are style, not defects.
#![allow(
    clippy::module_inception,
    clippy::too_many_arguments,
    clippy::large_enum_variant,
    clippy::type_complexity,
    clippy::enum_variant_names,
    clippy::wrong_self_convention
)]

pub mod blast;
pub mod cli;
pub mod config;
pub mod decide;
pub mod error;
pub mod export;
pub mod extract;
pub mod fsx;
pub mod git;
pub mod graph;
pub mod guide;
pub mod http;
pub mod index;
pub mod install;
pub mod js;
pub mod jsget;
mod jsprops;
pub mod jsre;
pub mod lang;
pub mod link;
pub mod lsp;
pub mod manifests;
pub mod mcp;
pub mod merkle;
pub mod model;
pub mod nav;
pub mod npath;
pub mod ops;
pub mod output;
pub mod par;
pub mod refs;
pub mod report;
pub mod review;
pub mod rules;
pub mod scan;
pub mod slice;
pub mod sort;
pub mod store;
pub mod tmpdir;
pub mod url;
pub mod usage;
pub mod watch;
pub mod workspace;
pub mod yaml;
pub mod zod;
