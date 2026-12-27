//! The `mriya recover` clap surface and its tag-resolution parsers.
//!
//! The resolution values stay as text here because this module is also
//! compiled into the build script that renders the man page, which cannot
//! depend on the crate. The command entry point validates the allocation tag
//! before any journal is opened.

use clap::Parser;

/// Arguments for the `mriya recover` subcommand.
///
/// Recovery needs no journal argument: it replays every journal in the state
/// directory, so an operator never has to know which allocation was
/// interrupted.
#[derive(Debug, Parser)]
pub(crate) struct RecoverCommand {
    /// Replay journals whose owning process could not be identified.
    ///
    /// A journal records no owner on a host where `/proc` is unavailable, so
    /// recovery cannot tell an interrupted run from a live one. Such a journal
    /// is kept unless this flag asserts that no run owns it.
    #[arg(long)]
    pub(crate) force: bool,
    /// Explicitly resolve a journal whose create-time root is unproven.
    ///
    /// Repeat for several journals. `TAG=VOLUME_ID` records an
    /// operator-verified root volume identifier; `TAG=removed` clears the
    /// marker after the operator confirms the unproven root and its server
    /// were removed. Without either, recovery leaves the server retained.
    #[arg(
        long = "resolve-unproven-root",
        value_name = "TAG=VALUE",
        value_parser = parse_unproven_root_resolution
    )]
    pub(crate) resolve_unproven_root: Vec<(String, UnprovenRootResolution)>,
    /// Explicitly resolve a journal whose create response reported a public
    /// address that could not be accounted for.
    ///
    /// `TAG=IP_ID` records an operator-verified owned dynamic public address;
    /// repeat it once per unaccounted address for the same tag, or for several
    /// journals. It cannot resolve a journal whose number of unaccounted
    /// addresses is unknown. `TAG=removed` clears every unaccounted address for
    /// that tag after the operator confirms they and their server were removed;
    /// it cannot be combined with an identifier for the same tag or repeated.
    /// Without a resolution, recovery leaves the server retained.
    #[arg(
        long = "resolve-unaccounted-address",
        value_name = "TAG=IP_ID|TAG=removed",
        value_parser = parse_unaccounted_address_resolution
    )]
    pub(crate) resolve_unaccounted_address: Vec<(String, UnaccountedAddressResolution)>,
}

/// Splits `TAG=VALUE` and validates both halves.
///
/// The tag stays text here because this module is also compiled into the
/// build script that renders the man page, which cannot depend on the crate.
/// The command entry point validates it as an allocation tag before any
/// journal is opened.
fn parse_tagged_value(
    argument: &str,
    expected: &str,
    value_label: &str,
) -> Result<(String, String), String> {
    let Some((tag_text, raw_value)) = argument.split_once('=') else {
        return Err(format!(
            "expected {expected} or TAG=removed, got {argument}"
        ));
    };
    let tag = tag_text.trim();
    if tag.is_empty() {
        return Err(String::from(
            "the resolution must name an allocation tag before `=`",
        ));
    }
    let value = raw_value.trim();
    if value.is_empty() {
        return Err(format!(
            "the resolution for {tag} must name a {value_label} or `removed`"
        ));
    }
    Ok((tag.to_owned(), value.to_owned()))
}

/// Explicit operator resolution for one unproven-root journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UnprovenRootResolution {
    /// Root volume identifier the operator verified as the create-time root.
    RootId(String),
    /// The operator confirmed the unproven root and its server were removed.
    Removed,
}

impl UnprovenRootResolution {
    /// Parses `TAG=VOLUME_ID` or `TAG=removed`.
    ///
    /// The tag stays text here because this module is also compiled into the
    /// build script that renders the man page, which cannot depend on the
    /// crate. The command entry point validates it as an allocation tag before
    /// any journal is opened.
    fn parse(argument: &str) -> Result<(String, Self), String> {
        let (tag, value) = parse_tagged_value(argument, "TAG=VOLUME_ID", "volume identifier")?;
        let resolution = if value == "removed" {
            Self::Removed
        } else {
            Self::RootId(value)
        };
        Ok((tag, resolution))
    }
}

/// Clap value parser for `--resolve-unproven-root`.
fn parse_unproven_root_resolution(
    argument: &str,
) -> Result<(String, UnprovenRootResolution), String> {
    UnprovenRootResolution::parse(argument)
}

/// Explicit operator resolution for one unaccounted-public-address journal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UnaccountedAddressResolution {
    /// Owned dynamic public address identifier the operator verified.
    AddressId(String),
    /// The operator confirmed the unaccounted addresses and server were
    /// removed.
    Removed,
}

impl UnaccountedAddressResolution {
    /// Parses `TAG=IP_ID` or `TAG=removed`.
    ///
    /// The tag stays text here because this module is also compiled into the
    /// build script that renders the man page, which cannot depend on the
    /// crate. The command entry point validates it as an allocation tag before
    /// any journal is opened.
    fn parse(argument: &str) -> Result<(String, Self), String> {
        let (tag, value) = parse_tagged_value(argument, "TAG=IP_ID", "public IP identifier")?;
        let resolution = if value == "removed" {
            Self::Removed
        } else {
            Self::AddressId(value)
        };
        Ok((tag, resolution))
    }
}

/// Clap value parser for `--resolve-unaccounted-address`.
fn parse_unaccounted_address_resolution(
    argument: &str,
) -> Result<(String, UnaccountedAddressResolution), String> {
    UnaccountedAddressResolution::parse(argument)
}
