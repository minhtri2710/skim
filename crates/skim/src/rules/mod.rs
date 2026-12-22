pub mod arch;
pub mod assess;
pub mod cache;
pub mod check;
pub mod config_ast;
pub mod embed;
pub mod goal;
pub mod idempotency;
pub mod imports;
pub mod lockfile;
pub mod metrics;
pub mod monorepo;
pub mod owners;
pub mod packages;
pub mod pattern;
pub mod pattern_pack;
mod pattern_ts;
pub mod radar;
pub mod reproduce;
pub mod rule;
pub mod sarif;
pub mod services;
pub mod taint;
pub mod taint_catalog;
pub mod triage;
pub mod unused;

#[cfg(test)]
mod arch_tests;
#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unused_tests;
