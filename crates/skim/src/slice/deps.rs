//! Interprocedural questions asked of the statement flow graph (not of taint): which values of a callee are the
//! delivery an entry point received, composed through the arguments of the calls on a path.
//!
//! This is not the taint analyzers' function summary (summary.rs). That one is the result of walking a function with
//! the taint environments of the checkers, keyed by the exact argument taint of a run. Here the summary of a call is
//! what the flow graph of its function says: the parameters of that function each positional argument derives from
//! (the reaching definitions of stmt.rs). It does not depend on any caller. It is made on first demand for a call a
//! path goes through (SourceView::call_sites), kept for the generation of the index and composed at each call of a
//! path with what the caller's own values were.

use std::collections::BTreeSet;

use super::stmt::{CallSite, Origin, Receiver, Unit};

/// The name a callee text calls: its last segment (query of pool.query, URL of new URL).
pub(crate) fn called_name(callee: &str) -> &str {
    let callee = callee.strip_prefix("new ").unwrap_or(callee);
    callee
        .rsplit(['.', ':', '>', '\\'])
        .next()
        .unwrap_or(callee)
}

/// Which values of a function are the delivery its path started from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// The function is the entry point: what it received is the delivery.
    Entry,
    /// A callee: the parameter slots whose arguments derive from the delivery (none when the call passes only
    /// values made on the spot or bound outside the function).
    Slots(BTreeSet<usize>),
    /// The arguments cannot be matched to the parameters (an ambiguous or dynamic call, a spread or keyword
    /// argument, another number of arguments, a receiver the signature may change): nothing the parameters carry is
    /// shown to be the delivery.
    Unknown,
}

impl Delivery {
    /// True when a value with this origin is shown to derive from the delivery.
    pub fn carries(&self, o: &Origin) -> bool {
        match self {
            Delivery::Entry => o.is_input(),
            Delivery::Slots(slots) => o.from_slots(slots),
            Delivery::Unknown => false,
        }
    }

    /// What the delivery reaches in a callee, given the calls its caller makes on the line of the call
    /// (SourceView::deliver) and what the delivery reaches in the caller. Unknown unless exactly one of them calls
    /// the callee's name, its arguments are positional and no more than the callee takes; a parameter without an
    /// argument (a default) carries nothing.
    pub fn into_callee(&self, sites: &[CallSite], name: &str, callee: &Unit) -> Delivery {
        let offset = match callee.receiver {
            Receiver::Absent => 0,
            Receiver::First => 1,
            Receiver::Unclear => return Delivery::Unknown,
        };
        let mut found = sites.iter().filter(|c| called_name(&c.callee) == name);
        let (Some(call), None) = (found.next(), found.next()) else {
            return Delivery::Unknown;
        };
        let Some(args) = &call.args else {
            return Delivery::Unknown;
        };
        if *self == Delivery::Unknown || args.len() + offset > callee.slot_count() {
            return Delivery::Unknown;
        }
        Delivery::Slots(
            args.iter()
                .enumerate()
                .filter(|(_, o)| self.carries(o))
                .map(|(i, _)| i + offset)
                .collect(),
        )
    }
}
