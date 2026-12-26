//! Opaque journal references and the typed recovery hints that name them.
//!
//! The ownership domain records resources and, on some exits, keeps the
//! recovery journal that describes them. A workflow error that reports the
//! kept journal must not name a command or a file-system type: those belong to
//! the adapters. [`JournalRef`] is the provider-neutral text that identifies
//! the journal, and [`RecoveryHint`] is the typed reason a caller keeps it.
//! The command-line layer renders both into operator instructions.

use std::fmt;

/// Opaque reference to a recovery journal.
///
/// A reference is whatever text the journal adapter uses to identify its
/// record, so it round-trips through [`JournalRef::parse`] and `Display`
/// without interpretation. The domain deliberately imposes no file-system
/// syntax: an adapter that maps a reference to a file owns that rule, and a
/// reference that is not a path is equally valid.
///
/// # Examples
///
/// ```
/// use mriya::ownership::JournalRef;
///
/// let reference = JournalRef::parse("runs/mriya-alloc-abc.json").expect("non-blank text");
/// assert_eq!(reference.as_str(), "runs/mriya-alloc-abc.json");
/// assert_eq!(reference.to_string(), "runs/mriya-alloc-abc.json");
/// assert_eq!(JournalRef::parse("   "), None);
/// ```
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct JournalRef(String);

impl JournalRef {
    /// Parses `value` as a journal reference, rejecting blank text.
    ///
    /// The text is kept verbatim, so a reference that a caller renders and
    /// parses again yields the same value.
    ///
    /// # Returns
    ///
    /// `Some` reference for text with at least one non-whitespace character,
    /// and `None` for blank text.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if value.trim().is_empty() {
            return None;
        }
        Some(Self(value.to_owned()))
    }

    /// Returns the reference text.
    #[must_use]
    pub const fn as_str(&self) -> &str { self.0.as_str() }

    /// Returns the reference text, consuming the wrapper.
    #[must_use]
    pub fn into_inner(self) -> String { self.0 }
}

impl AsRef<str> for JournalRef {
    fn as_ref(&self) -> &str { self.as_str() }
}

impl fmt::Display for JournalRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Typed reason a workflow keeps a recovery journal.
///
/// The variant carries data rather than a sentence, so every rendering of it
/// belongs to an adapter. A caller that prints instructions for the operator
/// matches on this value and supplies the wording; the domain never names a
/// command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryHint {
    /// The journal remains on disk and recovery must replay it.
    JournalKept {
        /// Reference that identifies the kept journal.
        reference: JournalRef,
    },
}

impl RecoveryHint {
    /// Builds the hint for a journal that remains on disk.
    #[must_use]
    pub const fn journal_kept(reference: JournalRef) -> Self { Self::JournalKept { reference } }

    /// Returns the kept journal's reference, when the hint names one.
    #[must_use]
    pub const fn reference(&self) -> &JournalRef {
        match self {
            Self::JournalKept { reference } => reference,
        }
    }
}

#[cfg(test)]
mod tests {
    //! Reference validation and hint accessors.

    use super::*;

    #[test]
    fn a_reference_keeps_its_text_verbatim() {
        let reference = JournalRef::parse("  runs/a b.json  ").expect("non-blank text");

        assert_eq!(reference.as_str(), "  runs/a b.json  ");
        assert_eq!(reference.to_string(), "  runs/a b.json  ");
    }

    #[test]
    fn a_blank_reference_is_rejected() {
        for blank in ["", "   ", "\t\n"] {
            assert_eq!(JournalRef::parse(blank), None, "{blank:?} must be rejected");
        }
    }

    #[test]
    fn a_kept_journal_hint_exposes_its_reference() {
        let reference = JournalRef::parse("runs/journal.json").expect("non-blank text");
        let hint = RecoveryHint::journal_kept(reference.clone());

        assert_eq!(hint.reference(), &reference);
    }
}
