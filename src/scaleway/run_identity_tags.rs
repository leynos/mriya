//! Production tag parsing and validation for run identities.

use super::{PRODUCTION_EXPIRY_TAG_PREFIX, PRODUCTION_RUN_TAG_PREFIX, ParsedRunIdentity};

/// Why a resource's tags could not be accepted as a production identity.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TagRejection {
    /// No production run tag was present.
    #[error("missing production run tag")]
    MissingRunTag,
    /// No absolute expiry tag was present.
    #[error("missing production expiry tag")]
    MissingExpiryTag,
    /// More than one production run tag or expiry tag was present.
    #[error("ambiguous production tags")]
    Ambiguous,
    /// A production-looking tag was syntactically invalid.
    #[error("malformed production tag {0:?}")]
    Malformed(String),
}

/// Parses the exact production run and expiry tags from `tags`.
///
/// Untagged resources return `Ok(None)`. A production-looking tag with a bad
/// format, or duplicate tags, is rejected so a sweep never guesses ownership:
/// `Ok(None)` means no production tag was found at all, whereas an `Err`
/// means at least one tag looked like a production tag but the pair was
/// incomplete, ambiguous, or malformed.
///
/// # Parameters
///
/// - `tags`: every tag reported on one resource.
///
/// # Returns
///
/// `Ok(Some(identity))` when the tags form exactly one valid production run
/// and expiry pair; `Ok(None)` when no production run or expiry tag is
/// present.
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
///
/// # Parameters
///
/// - `tag`: candidate tag text expected to start with `mriya-expires-`.
///
/// # Returns
///
/// The absolute expiry time in Unix epoch seconds when `tag` carries the
/// production expiry prefix and a decimal number; `None` for any other tag.
#[must_use]
pub fn parse_expiry_tag(tag: &str) -> Option<u64> {
    tag.strip_prefix(PRODUCTION_EXPIRY_TAG_PREFIX)?
        .parse::<u64>()
        .ok()
}
