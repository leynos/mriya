//! Production run identity and expiry tags for Scaleway resources.
//!
//! Every production allocation carries a unique run tag generated before the
//! create request and an absolute expiration tag derived from the run's finite
//! budget. An independent expiry sweep can find and remove resources that
//! outlived a dead client using only these tags.

use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use uuid::Uuid;

/// Prefix identifying a production run tag.
pub const PRODUCTION_RUN_TAG_PREFIX: &str = "mriya-run-";
/// Prefix identifying an absolute expiry tag (Unix seconds).
pub const PRODUCTION_EXPIRY_TAG_PREFIX: &str = "mriya-expires-";
/// Grace period the expiry sweep waits after the expiry tag before acting.
pub const EXPIRY_SWEEP_GRACE: Duration = Duration::from_secs(120);

/// Why a production run identity could not be constructed or parsed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RunIdentityError {
    /// The absolute expiration time could not be represented.
    ExpiryUnrepresentable,
    /// A tag did not match the production format.
    InvalidTag(String),
}

impl fmt::Display for RunIdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExpiryUnrepresentable => {
                formatter.write_str("run expiry time cannot be represented as Unix seconds")
            }
            Self::InvalidTag(tag) => write!(formatter, "invalid production tag: {tag:?}"),
        }
    }
}

impl std::error::Error for RunIdentityError {}

/// Production identity attached to every resource a run creates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunIdentity {
    /// Exact production run tag, for example `mriya-run-<uuid>`.
    run_tag: String,
    /// Absolute expiration time as Unix epoch seconds.
    expires_at_epoch_secs: u64,
}

impl RunIdentity {
    /// Creates an identity for `run_id` expiring at `expires_at`.
    ///
    /// # Errors
    ///
    /// Returns [`RunIdentityError::ExpiryUnrepresentable`] when `expires_at`
    /// is before the Unix epoch or too far in the future.
    pub fn with_run_id(run_id: Uuid, expires_at: SystemTime) -> Result<Self, RunIdentityError> {
        let expires_at_epoch_secs = expires_at
            .duration_since(UNIX_EPOCH)
            .map_err(|_| RunIdentityError::ExpiryUnrepresentable)?
            .as_secs();
        Ok(Self {
            run_tag: format!("{PRODUCTION_RUN_TAG_PREFIX}{}", run_id.simple()),
            expires_at_epoch_secs,
        })
    }

    /// Generates a new UUID and identity expiring at `expires_at`.
    ///
    /// # Errors
    ///
    /// Returns [`RunIdentityError::ExpiryUnrepresentable`] for an expiry that
    /// cannot be represented.
    pub fn generate(expires_at: SystemTime) -> Result<Self, RunIdentityError> {
        Self::with_run_id(Uuid::new_v4(), expires_at)
    }

    /// Generates an identity expiring `timeout` from `now`.
    ///
    /// # Errors
    ///
    /// Returns [`RunIdentityError::ExpiryUnrepresentable`] when the sum cannot
    /// be represented.
    pub fn generate_for_timeout(
        now: SystemTime,
        timeout: Duration,
    ) -> Result<Self, RunIdentityError> {
        let expires_at = now
            .checked_add(timeout)
            .ok_or(RunIdentityError::ExpiryUnrepresentable)?;
        Self::generate(expires_at)
    }

    /// Creates an identity for `run_tag` and `expires_at_epoch_secs`, used by
    /// the expiry sweep when it finds a resource by its exact production tag.
    ///
    /// # Errors
    ///
    /// Returns [`RunIdentityError::InvalidTag`] when `run_tag` is not exactly
    /// one valid production tag.
    pub fn from_tags(
        run_tag: impl Into<String>,
        expires_at_epoch_secs: u64,
    ) -> Result<Self, RunIdentityError> {
        let validated_tag = run_tag.into();
        if !is_valid_run_tag(&validated_tag) {
            return Err(RunIdentityError::InvalidTag(validated_tag));
        }
        Ok(Self {
            run_tag: validated_tag,
            expires_at_epoch_secs,
        })
    }

    /// Returns the full identity as a parsed identity.
    #[must_use]
    pub fn parsed(&self) -> ParsedRunIdentity {
        ParsedRunIdentity {
            run_tag: self.run_tag.clone(),
            expires_at_epoch_secs: self.expires_at_epoch_secs,
        }
    }

    /// Returns the exact production run tag.
    #[must_use]
    pub fn run_tag(&self) -> &str { &self.run_tag }

    /// Returns the absolute expiry time as Unix seconds.
    #[must_use]
    pub const fn expires_at_epoch_secs(&self) -> u64 { self.expires_at_epoch_secs }

    /// Returns the absolute expiry tag.
    #[must_use]
    pub fn expiry_tag(&self) -> String {
        format!(
            "{PRODUCTION_EXPIRY_TAG_PREFIX}{}",
            self.expires_at_epoch_secs
        )
    }

    /// Returns the run tag and expiry tag as a pair.
    #[must_use]
    pub fn tags(&self) -> Vec<String> { vec![self.run_tag.clone(), self.expiry_tag()] }

    /// Returns whether `now_epoch_secs` is past the expiry plus the sweep
    /// grace.
    #[must_use]
    pub const fn is_sweepable_at(&self, now_epoch_secs: u64, grace: Duration) -> bool {
        now_epoch_secs >= self.expires_at_epoch_secs.saturating_add(grace.as_secs())
    }
}

impl fmt::Display for RunIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.run_tag)
    }
}

/// Parsed production identity recovered from a resource's tags.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedRunIdentity {
    /// Exact production run tag.
    pub run_tag: String,
    /// Absolute expiry time as Unix seconds.
    pub expires_at_epoch_secs: u64,
}

impl ParsedRunIdentity {
    /// Returns whether this identity is expired at `now_epoch_secs` after the
    /// configured sweep grace.
    #[must_use]
    pub const fn is_expired_at(&self, now_epoch_secs: u64, grace: Duration) -> bool {
        now_epoch_secs >= self.expires_at_epoch_secs.saturating_add(grace.as_secs())
    }
}

/// Why a resource's tags could not be accepted as a production identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TagRejection {
    /// No production run tag was present.
    MissingRunTag,
    /// No absolute expiry tag was present.
    MissingExpiryTag,
    /// More than one production run tag or expiry tag was present.
    Ambiguous,
    /// A production-looking tag was syntactically invalid.
    Malformed(String),
}

impl fmt::Display for TagRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingRunTag => formatter.write_str("missing production run tag"),
            Self::MissingExpiryTag => formatter.write_str("missing production expiry tag"),
            Self::Ambiguous => formatter.write_str("ambiguous production tags"),
            Self::Malformed(tag) => write!(formatter, "malformed production tag {tag:?}"),
        }
    }
}

/// Parses the exact production run and expiry tags from `tags`.
///
/// A resource without any production tag returns `Ok(None)` so untagged
/// resources are ignored rather than treated as malformed. A production-looking
/// tag with a bad format, or duplicate run/expiry tags, is rejected so a sweep
/// never guesses ownership.
///
/// # Errors
///
/// Returns [`TagRejection`] when production tags are present but incomplete,
/// ambiguous, or malformed.
pub fn parse_production_tags(tags: &[String]) -> Result<Option<ParsedRunIdentity>, TagRejection> {
    let mut run_tags: Vec<&str> = Vec::new();
    let mut expiry_tags: Vec<&str> = Vec::new();
    for tag in tags {
        if tag.starts_with(PRODUCTION_RUN_TAG_PREFIX) {
            if !is_valid_run_tag(tag) {
                return Err(TagRejection::Malformed(tag.clone()));
            }
            run_tags.push(tag);
        } else if tag.starts_with(PRODUCTION_EXPIRY_TAG_PREFIX) {
            if parse_expiry_tag(tag).is_none() {
                return Err(TagRejection::Malformed(tag.clone()));
            }
            expiry_tags.push(tag);
        }
    }
    if run_tags.is_empty() && expiry_tags.is_empty() {
        return Ok(None);
    }
    if run_tags.len() > 1 || expiry_tags.len() > 1 {
        return Err(TagRejection::Ambiguous);
    }
    let Some(run_tag) = run_tags.first() else {
        return Err(TagRejection::MissingRunTag);
    };
    let Some(expiry_tag) = expiry_tags.first() else {
        return Err(TagRejection::MissingExpiryTag);
    };
    let Some(expires_at_epoch_secs) = parse_expiry_tag(expiry_tag) else {
        return Err(TagRejection::Malformed((*expiry_tag).to_owned()));
    };
    Ok(Some(ParsedRunIdentity {
        run_tag: (*run_tag).to_owned(),
        expires_at_epoch_secs,
    }))
}

/// Returns whether `tag` is a syntactically valid production run tag.
#[must_use]
pub fn is_valid_run_tag(tag: &str) -> bool {
    tag.strip_prefix(PRODUCTION_RUN_TAG_PREFIX)
        .is_some_and(|suffix| {
            suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Parses the absolute expiry time from an expiry tag.
#[must_use]
pub fn parse_expiry_tag(tag: &str) -> Option<u64> {
    tag.strip_prefix(PRODUCTION_EXPIRY_TAG_PREFIX)?
        .parse::<u64>()
        .ok()
}

#[cfg(test)]
mod tests {
    //! Unit tests for production tag formatting and parsing.

    use super::*;

    fn identity() -> RunIdentity {
        RunIdentity::with_run_id(
            Uuid::parse_str("00000000-0000-4000-8000-000000000001").expect("uuid"),
            UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        )
        .expect("identity")
    }

    #[test]
    fn tags_round_trip_through_the_parser() {
        let identity = identity();
        let parsed = parse_production_tags(&identity.tags())
            .expect("valid tags")
            .expect("present");
        assert_eq!(parsed.run_tag, identity.run_tag());
        assert_eq!(parsed.expires_at_epoch_secs, 1_700_000_000);
    }

    #[test]
    fn untagged_resources_return_none() {
        assert_eq!(
            parse_production_tags(&[String::from("mriya"), String::from("cache")]),
            Ok(None)
        );
    }

    #[test]
    fn malformed_and_incomplete_tag_sets_are_rejected() {
        let identity = identity();
        assert_eq!(
            parse_production_tags(&[identity.expiry_tag()]),
            Err(TagRejection::MissingRunTag)
        );
        assert_eq!(
            parse_production_tags(&[identity.run_tag().to_owned()]),
            Err(TagRejection::MissingExpiryTag)
        );
        assert!(matches!(
            parse_production_tags(&[String::from("mriya-run-not-a-uuid"), identity.expiry_tag()]),
            Err(TagRejection::Malformed(_))
        ));
        assert!(matches!(
            parse_production_tags(&[
                identity.run_tag().to_owned(),
                identity.run_tag().to_owned(),
                identity.expiry_tag(),
            ]),
            Err(TagRejection::Ambiguous)
        ));
    }

    #[test]
    fn expiry_and_grace_are_both_required_before_sweeping() {
        let identity = identity();
        assert!(!identity.is_sweepable_at(1_700_000_000, EXPIRY_SWEEP_GRACE));
        assert!(!identity.is_sweepable_at(1_700_000_119, EXPIRY_SWEEP_GRACE));
        assert!(identity.is_sweepable_at(1_700_000_120, EXPIRY_SWEEP_GRACE));
    }
}
