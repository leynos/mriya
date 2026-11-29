//! Small domain values the campaign facts use in place of bare strings.
//!
//! A workload, campaign or run identity is not interchangeable with any other
//! string, so naming the type keeps a call site from passing the wrong one and
//! keeps the string-heavy argument ratio of the facts module low.

/// A workload identifier the protocol defines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WorkloadId<'a>(pub(crate) &'a str);

/// A campaign identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CampaignId<'a>(pub(crate) &'a str);

/// A working-tree status listing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StatusText<'a>(pub(crate) &'a str);

/// A version banner a tool printed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VersionBanner<'a>(pub(crate) &'a str);

/// A repository remote URL before it is redacted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RemoteUrl<'a>(pub(crate) &'a str);

/// A complete command vector before it is escaped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CommandVector<'a>(pub(crate) &'a [String]);

/// The arguments of one git invocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GitArguments<'a>(pub(crate) &'a [&'a str]);

/// The campaign and run a phase record belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RecordScope<'a> {
    /// Identifier of the campaign.
    pub(crate) campaign_id: &'a str,
    /// Identifier of the run within that campaign.
    pub(crate) run_id: &'a str,
}
