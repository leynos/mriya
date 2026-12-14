//! The filter policy and rsync arguments of one transfer.
//!
//! The syncer decides what to send and where; this module turns that decision
//! into the argument list, keeping option order and the `--` terminator in one
//! place.

use std::ffi::OsString;

use camino::Utf8Path;
use mockable::Env;

use super::{
    SyncError,
    syncer::Syncer,
    types::{CommandRunner, SyncDestination},
};

/// Which filter policy an rsync transfer applies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RsyncFilter {
    /// Apply the source's `.gitignore` filter and exclude `.git/`.
    GitIgnore,
    /// Transfer the staged tree exactly, excluding only `.git/`.
    Exact,
}

impl RsyncFilter {
    /// Returns the rsync option that implements the policy, if any.
    const fn option(self) -> Option<&'static str> {
        match self {
            Self::GitIgnore => Some("--filter=:- .gitignore"),
            Self::Exact => None,
        }
    }
}

/// Which tree policy one transfer applies.
#[derive(Clone, Copy)]
pub(super) enum RsyncTree<'a> {
    /// A working tree, filtered by its `.gitignore` files.
    Working(&'a Utf8Path, &'a SyncDestination),
    /// A staged tree sent exactly as recorded.
    Staged(&'a Utf8Path, &'a SyncDestination),
}

impl<'a> RsyncTree<'a> {
    /// Names a working tree to send through its `.gitignore` filter.
    #[must_use]
    pub(super) const fn working(source: &'a Utf8Path, destination: &'a SyncDestination) -> Self {
        Self::Working(source, destination)
    }

    /// Names a staged tree to send exactly, without re-applying the filter.
    #[must_use]
    pub(super) const fn staged(source: &'a Utf8Path, destination: &'a SyncDestination) -> Self {
        Self::Staged(source, destination)
    }

    /// Builds the transfer this policy describes.
    #[must_use]
    pub(super) const fn transfer(self) -> RsyncTransfer<'a> {
        match self {
            Self::Working(source, destination) => {
                RsyncTransfer::new(source, destination, RsyncFilter::GitIgnore)
            }
            Self::Staged(source, destination) => {
                RsyncTransfer::new(source, destination, RsyncFilter::Exact)
            }
        }
    }
}

/// One rsync transfer's source, destination and filter policy.
#[derive(Clone, Copy)]
pub(super) struct RsyncTransfer<'a> {
    /// Directory to send.
    source: &'a Utf8Path,
    /// Where the transfer lands.
    destination: &'a SyncDestination,
    /// Which files the transfer includes.
    filter: RsyncFilter,
}

impl<'a> RsyncTransfer<'a> {
    /// Names the directory to send, its destination and the filter policy.
    #[must_use]
    pub(super) const fn new(
        source: &'a Utf8Path,
        destination: &'a SyncDestination,
        filter: RsyncFilter,
    ) -> Self {
        Self {
            source,
            destination,
            filter,
        }
    }
}

impl<R: CommandRunner> Syncer<R> {
    /// Builds the rsync argument list for a git-aware transfer.
    #[cfg(test)]
    pub(super) fn build_rsync_args(
        &self,
        source: &Utf8Path,
        destination: &SyncDestination,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        self.build_rsync_args_with_filter(
            &RsyncTransfer::new(source, destination, RsyncFilter::GitIgnore),
            env,
        )
    }

    /// Builds the rsync argument list for one transfer with `filter`.
    pub(super) fn build_rsync_args_with_filter(
        &self,
        transfer: &RsyncTransfer<'_>,
        env: &(impl Env + ?Sized),
    ) -> Result<Vec<OsString>, SyncError> {
        let RsyncTransfer {
            source,
            destination,
            filter,
        } = *transfer;
        if !source.is_dir() {
            return Err(SyncError::MissingSource {
                path: source.to_path_buf(),
            });
        }

        let mut args = vec![OsString::from("-az"), OsString::from("--delete")];
        if let Some(option) = filter.option() {
            args.push(OsString::from(option));
        }
        if filter == RsyncFilter::Exact {
            // Same-size, same-mtime files can differ; an exact transfer must
            // compare contents rather than trust the quick check.
            args.push(OsString::from("--checksum"));
        }
        args.push(OsString::from("--exclude"));
        args.push(OsString::from(".git/"));

        // `--` must follow every option and option value: an earlier
        // terminator would make rsync read the remaining flags as operands.
        // It must also immediately precede the paths, because a source or
        // destination that begins with `-` would otherwise be parsed as an
        // option and could silently transfer nothing.
        match destination {
            SyncDestination::Remote {
                user,
                host,
                port,
                path,
            } => {
                let remote_shell = self.build_remote_shell(*port, env)?;
                let rsync_host = if host.contains(':') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                args.push(OsString::from("--rsh"));
                args.push(OsString::from(remote_shell));
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(format!("{user}@{rsync_host}:{path}")));
            }
            SyncDestination::Local { path } => {
                args.push(OsString::from("--"));
                args.push(OsString::from(format!("{source}/")));
                args.push(OsString::from(path));
            }
        }

        Ok(args)
    }
}
