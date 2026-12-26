//! `control1`, the control index (`docs/control-index.md`), without I/O: which contracts an
//! address can act on, alone or as one of several. The records ([`layout`]), what a reader
//! checks of each ([`read`]), and the rule of the one kind of control covered so far, the
//! owners of a Safe ([`safe`]).

pub mod layout;
pub mod read;
pub mod safe;

use anyhow::{Result, ensure};

/// A kind of control and the version of the rule that finds it. A kind number and a rule
/// version keep their meaning for good: a changed rule (Safe: another list of singletons) is
/// a new version, and an index moves to it with a new base only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KindRule {
    pub kind: u8,
    pub rule: u16,
}

/// Owner of a Safe ([`safe`]).
pub const SAFE_OWNER: u8 = 1;

/// The kinds this crate finds and checks, with the newest rule of each.
pub const KNOWN: &[KindRule] = &[KindRule {
    kind: SAFE_OWNER,
    rule: safe::RULE,
}];

/// The name of a kind, for the tool and the browser; `None` for one this crate does not know.
pub fn kind_name(kind: u8) -> Option<&'static str> {
    match kind {
        SAFE_OWNER => Some("safe-owner"),
        _ => None,
    }
}

/// Covered kinds as a record lists them: at least one, ascending, each once.
pub fn check_kinds(kinds: &[KindRule]) -> Result<()> {
    ensure!(!kinds.is_empty(), "an index that covers no kind of control");
    ensure!(
        kinds.windows(2).all(|w| w[0].kind < w[1].kind),
        "covered kinds not ascending"
    );
    ensure!(
        kinds.iter().all(|k| k.kind > 0 && k.rule > 0),
        "kind or rule 0"
    );
    Ok(())
}
