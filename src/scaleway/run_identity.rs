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
    /// # Parameters
    ///
    /// - `run_id`: UUID identifying this run.
    /// - `expires_at`: absolute expiration time.
    ///
    /// # Returns
    ///
    /// A production identity carrying the run and expiry tags.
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
    /// # Parameters
    ///
    /// - `expires_at`: absolute expiration time.
    ///
    /// # Returns
    ///
    /// A production identity for a freshly generated UUID.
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
    /// # Parameters
    ///
    /// - `now`: starting time.
    /// - `timeout`: duration added to `now` for the expiry.
    ///
    /// # Returns
    ///
    /// A production identity expiring at `now + timeout`.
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
    /// # Parameters
    ///
    /// - `run_tag`: exact production run tag found on a resource.
    /// - `expires_at_epoch_secs`: expiry time in Unix epoch seconds.
    ///
    /// # Returns
    ///
    /// A production identity wrapping that tag and expiry.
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
    ///
    /// # Returns
    ///
    /// A clone of the run tag and expiry in parsed form.
    #[must_use]
    pub fn parsed(&self) -> ParsedRunIdentity {
        ParsedRunIdentity {
            run_tag: self.run_tag.clone(),
            expires_at_epoch_secs: self.expires_at_epoch_secs,
        }
    }

    /// Returns the exact production run tag.
    ///
    /// # Returns
    ///
    /// The `mriya-run-<uuid>` tag.
    #[must_use]
    pub fn run_tag(&self) -> &str { &self.run_tag }

    /// Returns the absolute expiry time as Unix seconds.
    ///
    /// # Returns
    ///
    /// The expiry time in Unix epoch seconds.
    #[must_use]
    pub const fn expires_at_epoch_secs(&self) -> u64 { self.expires_at_epoch_secs }

    /// Returns the absolute expiry tag.
    ///
    /// # Returns
    ///
    /// The `mriya-expires-<seconds>` tag.
    #[must_use]
    pub fn expiry_tag(&self) -> String {
        format!(
            "{PRODUCTION_EXPIRY_TAG_PREFIX}{}",
            self.expires_at_epoch_secs
        )
    }

    /// Returns the run tag and expiry tag as a pair.
    ///
    /// # Returns
    ///
    /// Two tags: the run tag followed by the expiry tag.
    #[must_use]
    pub fn tags(&self) -> Vec<String> { vec![self.run_tag.clone(), self.expiry_tag()] }

    /// Returns whether `now_epoch_secs` is past the expiry plus the sweep
    /// grace.
    ///
    /// # Parameters
    ///
    /// - `now_epoch_secs`: current time in Unix epoch seconds.
    /// - `grace`: extra delay after expiry before sweeping.
    ///
    /// # Returns
    ///
    /// `true` once the expiry plus grace has elapsed.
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
    ///
    /// # Parameters
    ///
    /// - `now_epoch_secs`: current time in Unix epoch seconds.
    /// - `grace`: extra delay after expiry before sweeping.
    ///
    /// # Returns
    ///
    /// `true` once the expiry plus grace has elapsed.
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
/// Untagged resources return `Ok(None)`. A production-looking tag with a bad
/// format, or duplicate tags, is rejected so a sweep never guesses ownership.
///
/// # Errors
///
/// Returns [`TagRejection`] when production tags are present but incomplete,
/// ambiguous, or malformed.
pub fn parse_production_tags(tags: &[String]) -> Result<Option<ParsedRunIdentity>, TagRejection> {
    ProductionTagSet::collect(tags)?.validate()
}

/// One production tag classified while parsing a resource's tag list.
enum ProductionTag<'a> {
    /// Exact production run tag.
    Run(&'a str),
    /// Parsed absolute expiry seconds from an expiry tag.
    Expiry(u64),
}

impl<'a> ProductionTag<'a> {
    /// Classifies one tag, rejecting production-looking tags that cannot name
    /// exact ownership.
    fn classify(tag: &'a str) -> Result<Option<Self>, TagRejection> {
        if tag.starts_with(PRODUCTION_RUN_TAG_PREFIX) {
            return is_valid_run_tag(tag)
                .then_some(Self::Run(tag))
                .ok_or_else(|| TagRejection::Malformed(tag.to_owned()))
                .map(Some);
        }
        if tag.starts_with(PRODUCTION_EXPIRY_TAG_PREFIX) {
            return parse_expiry_tag(tag)
                .map(|expires_at| Some(Self::Expiry(expires_at)))
                .ok_or_else(|| TagRejection::Malformed(tag.to_owned()));
        }
        Ok(None)
    }
}

/// Production tags collected from one resource before validation.
#[derive(Default)]
struct ProductionTagSet<'a> {
    /// Exact run tags found, in input order.
    run_tags: Vec<&'a str>,
    /// Parsed expiry times found, in input order.
    expiry_times: Vec<u64>,
}

impl<'a> ProductionTagSet<'a> {
    /// Collects and classifies every tag on one resource.
    fn collect(tags: &'a [String]) -> Result<Self, TagRejection> {
        let mut collected = Self::default();
        for tag in tags {
            match ProductionTag::classify(tag)? {
                Some(ProductionTag::Run(run_tag)) => collected.run_tags.push(run_tag),
                Some(ProductionTag::Expiry(expires_at)) => {
                    collected.expiry_times.push(expires_at);
                }
                None => {}
            }
        }
        Ok(collected)
    }

    /// Validates uniqueness and completeness for one tag pair.
    fn validate(self) -> Result<Option<ParsedRunIdentity>, TagRejection> {
        if self.run_tags.is_empty() && self.expiry_times.is_empty() {
            return Ok(None);
        }
        if self.run_tags.len() > 1 || self.expiry_times.len() > 1 {
            return Err(TagRejection::Ambiguous);
        }
        let run_tag = self.run_tags.first().ok_or(TagRejection::MissingRunTag)?;
        let expires_at_epoch_secs = self
            .expiry_times
            .first()
            .copied()
            .ok_or(TagRejection::MissingExpiryTag)?;
        Ok(Some(ParsedRunIdentity {
            run_tag: (*run_tag).to_owned(),
            expires_at_epoch_secs,
        }))
    }
}

/// Returns whether `tag` is a syntactically valid production run tag.
///
/// # Parameters
///
/// - `tag`: candidate tag text.
///
/// # Returns
///
/// `true` for `mriya-run-` followed by exactly 32 hexadecimal digits.
#[must_use]
pub fn is_valid_run_tag(tag: &str) -> bool {
    tag.strip_prefix(PRODUCTION_RUN_TAG_PREFIX)
        .is_some_and(|suffix| {
            suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// Parses the Unix epoch seconds from an expiry tag, or `None` when invalid.
#[must_use]
pub fn parse_expiry_tag(tag: &str) -> Option<u64> {
    tag.strip_prefix(PRODUCTION_EXPIRY_TAG_PREFIX)?
        .parse::<u64>()
        .ok()
}

#[cfg(test)]
#[path = "run_identity_tests.rs"]
mod tests;
