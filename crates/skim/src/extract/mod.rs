//! The TypeScript and JavaScript frontend: programs from tsconfig.json files with TypeScript 5.9 option semantics.
pub mod calls;
pub mod catalog;
pub mod effects;
pub mod entrypoints;
mod filematch;
pub mod modules;
pub mod options;
pub mod program;
pub mod refs;
pub mod resolver;
pub mod symbols;
#[cfg(test)]
pub mod testkit;
mod ts5opts;
pub mod tslibs;
pub mod util;

/// The TypeScript version whose semantics the frontend reproduces (lib files, typesVersions, defaults).
pub const TS_VERSION: &str = "5.9.3";
