//! Wrapper marker lines extracted from scripted guest command payloads.
//!
//! The bounded guest wrapper generates a fresh nonce per call and embeds its
//! marker lines in the command text it sends. The comparison double reads the
//! same marker back from the payload so a scripted wrapper outcome
//! authenticates exactly as the real wrapper would.

/// A wrapper marker line the double extracts from a command payload.
#[derive(Clone, Copy, Debug)]
pub(super) enum Marker {
    /// The deadline stop marker.
    Lifetime,
    /// The wrapper failure marker.
    Wrapper,
}

impl Marker {
    /// Returns the literal prefix each marker line begins with.
    fn prefix(self) -> &'static str {
        match self {
            Self::Lifetime => "mriya: command lifetime exceeded ",
            Self::Wrapper => "mriya: deadline wrapper failed ",
        }
    }

    /// Returns the exact marker line embedded in `payload`.
    pub(super) fn extract(self, payload: &str) -> String {
        let prefix = self.prefix();
        let start = payload.find(prefix).unwrap_or(payload.len()) + prefix.len();
        let tail = payload.get(start.min(payload.len())..).unwrap_or_default();
        let end = tail
            .find(|character: char| {
                character == '\'' || character == '\n' || character.is_whitespace()
            })
            .unwrap_or(tail.len());
        format!("{prefix}{}", tail.get(..end).unwrap_or_default())
    }
}
