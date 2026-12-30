// A faithful port keeps the reference's module layout and function shapes: these lints are style, not defects.
#![allow(
    clippy::module_inception,
    clippy::too_many_arguments,
    clippy::large_enum_variant,
    clippy::type_complexity,
    clippy::enum_variant_names,
    clippy::wrong_self_convention
)]

pub mod artifact;
pub mod blast;
pub mod cite;
pub mod cli;
pub mod config;
pub mod decide;
pub mod embed;
pub mod error;
pub mod export;
pub(crate) mod extract;
pub mod fsx;
pub mod git;
pub mod graph;
pub mod guide;
pub mod http;
pub mod index;
pub mod install;
pub mod lang;
pub mod link;
pub mod lsp;
pub mod manifests;
pub mod mcp;
pub mod nav;
pub mod npath;
pub mod ops;
pub mod par;
pub mod reads;
pub mod refs;
pub mod report;
pub mod review;
pub mod rules;
pub mod scan;
pub mod slice;
pub mod store;
pub mod telemetry;
pub mod testgen;
pub mod tmpdir;
pub mod url;
pub mod usage;
pub mod watch;
pub mod workspace;
