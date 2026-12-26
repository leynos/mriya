//! Validation of the collection request and preparation of its destination.
//!
//! A collection request names relative paths inside the remote workspace and
//! a local destination directory. Validation happens before any instance is
//! created, so an unsafe path or a non-empty destination is reported without
//! spending money. The destination is prepared once and stored as a canonical
//! absolute path, so a local operand containing `:` is never mistaken for a
//! remote rsync operand.

use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use thiserror::Error;

/// Staging directory, relative to the destination, used to fetch digest
/// listings before parsing.
pub const STAGING_DIRECTORY_NAME: &str = ".mriya-collect";

/// File name of the run manifest, relative to the destination.
pub const MANIFEST_FILE_NAME: &str = "mriya-manifest.json";

/// Errors raised while building a [`CollectionRequest`].
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CollectSpecError {
    /// The path was empty after normalization.
    #[error("collection path must not be empty")]
    EmptyPath,
    /// The path began with `/`.
    #[error("collection path `{path}` must be relative to the remote workspace")]
    AbsolutePath {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained a parent-directory component.
    #[error("collection path `{path}` must not contain `..`")]
    ParentComponent {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained an empty or current-directory component.
    #[error("collection path `{path}` contains an invalid component")]
    InvalidComponent {
        /// The rejected path as supplied.
        path: String,
    },
    /// The path contained an ASCII control character.
    #[error("collection path `{path}` must not contain ASCII control characters")]
    ControlCharacter {
        /// The rejected path as supplied.
        path: String,
    },
    /// The normalized path began with `-`.
    #[error("collection path `{path}` must not begin with `-`")]
    LeadingDash {
        /// The rejected path as supplied.
        path: String,
    },
    /// The first component is reserved for Mriya's own files.
    #[error("collection path `{path}` uses the reserved name `{name}` as its first component")]
    ReservedName {
        /// The rejected path as supplied.
        path: String,
        /// The reserved component that was found.
        name: String,
    },
    /// Two declared paths are identical.
    #[error("collection path `{path}` is declared more than once")]
    Duplicate {
        /// The duplicated normalized path.
        path: String,
    },
    /// One declared path lies inside another.
    #[error("collection path `{inner}` is nested inside `{outer}`")]
    Nested {
        /// The enclosing path.
        outer: String,
        /// The path inside `outer`.
        inner: String,
    },
    /// A filesystem operation on the destination failed.
    #[error("failed to prepare collection destination `{path}`: {message}")]
    DestinationIo {
        /// The destination path being prepared.
        path: Utf8PathBuf,
        /// Underlying error text.
        message: String,
    },
    /// The destination already exists and holds entries.
    #[error("collection destination `{path}` must be empty or absent")]
    DestinationNotEmpty {
        /// The non-empty destination path.
        path: Utf8PathBuf,
    },
    /// The current working directory could not be read as UTF-8 while
    /// resolving a relative destination.
    #[error("cannot resolve a relative collection destination: {message}")]
    WorkingDirectory {
        /// Underlying error text.
        message: String,
    },
}

/// A validated relative path below the remote workspace.
///
/// Trailing slashes are stripped and a leading `./` is removed, so `results/`
/// and `./results` both name the directory `results`. The normalized path is
/// guaranteed to be non-empty, relative, free of `.` and `..` components and
/// ASCII control characters, not begin with `-`, and not start with a reserved
/// name.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CollectPath {
    /// The normalized relative path.
    normalized: String,
}

impl CollectPath {
    /// Validates and normalizes `raw` into a [`CollectPath`].
    ///
    /// # Errors
    ///
    /// Returns a [`CollectSpecError`] variant naming the rule `raw` broke.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::collect::CollectPath;
    ///
    /// assert_eq!(
    ///     CollectPath::parse("results/").map(|p| p.as_str().to_owned()),
    ///     Ok(String::from("results"))
    /// );
    /// assert!(CollectPath::parse("../escape").is_err());
    /// ```
    pub fn parse(raw: &str) -> Result<Self, CollectSpecError> {
        if raw.chars().any(is_control_character) {
            return Err(CollectSpecError::ControlCharacter {
                path: raw.to_owned(),
            });
        }
        if raw.starts_with('/') {
            return Err(CollectSpecError::AbsolutePath {
                path: raw.to_owned(),
            });
        }

        let normalized = normalize(raw);
        if normalized.is_empty() || normalized == "." {
            return Err(CollectSpecError::EmptyPath);
        }
        validate_components(raw, &normalized)?;
        if normalized.starts_with('-') {
            return Err(CollectSpecError::LeadingDash {
                path: raw.to_owned(),
            });
        }
        validate_reserved(first_component(&normalized), raw)?;

        Ok(Self { normalized })
    }

    /// Returns the normalized relative path.
    #[must_use]
    pub fn as_str(&self) -> &str { &self.normalized }

    /// Returns the path's components in order.
    fn components(&self) -> impl Iterator<Item = &str> { self.normalized.split('/') }

    /// Returns the path as a `Utf8Path`.
    #[must_use]
    pub fn as_path(&self) -> &Utf8Path { Utf8Path::new(&self.normalized) }
}

impl std::fmt::Display for CollectPath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.normalized)
    }
}

/// Returns whether `ch` is an ASCII control character (0x00-0x1F or 0x7F).
const fn is_control_character(ch: char) -> bool {
    matches!(ch, '\u{0000}'..='\u{001F}' | '\u{007F}')
}

/// Strips trailing slashes and leading `./` segments from `raw`.
fn normalize(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('/');
    let mut rest = trimmed;
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    rest.to_owned()
}

/// Rejects `.`, `..` and empty components.
fn validate_components(raw: &str, normalized: &str) -> Result<(), CollectSpecError> {
    for component in normalized.split('/') {
        if component == ".." {
            return Err(CollectSpecError::ParentComponent {
                path: raw.to_owned(),
            });
        }
        if component.is_empty() || component == "." {
            return Err(CollectSpecError::InvalidComponent {
                path: raw.to_owned(),
            });
        }
    }
    Ok(())
}

/// Returns the first path component of a validated path.
fn first_component(normalized: &str) -> &str { normalized.split('/').next().unwrap_or(normalized) }

/// Rejects a first component reserved for Mriya's own files.
fn validate_reserved(first: &str, raw: &str) -> Result<(), CollectSpecError> {
    if first == MANIFEST_FILE_NAME || first == STAGING_DIRECTORY_NAME {
        return Err(CollectSpecError::ReservedName {
            path: raw.to_owned(),
            name: first.to_owned(),
        });
    }
    Ok(())
}

/// A validated request to collect `paths` into a prepared destination.
///
/// The destination is the canonical absolute path of the directory that was
/// created (when absent) or confirmed empty (when present). An empty path
/// list is valid and requests only a manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CollectionRequest {
    /// Validated relative paths to collect.
    paths: Vec<CollectPath>,
    /// Canonical absolute local destination.
    destination: Utf8PathBuf,
}

impl CollectionRequest {
    /// Builds a request, validating path uniqueness and nesting, and prepares
    /// the destination directory.
    ///
    /// # Errors
    ///
    /// Returns [`CollectSpecError::Duplicate`] or [`CollectSpecError::Nested`]
    /// for incompatible paths, or a destination error when the directory
    /// cannot be created, is not a directory, or is not empty.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use mriya::collect::{CollectPath, CollectionRequest};
    ///
    /// let request = CollectionRequest::new(
    ///     vec![CollectPath::parse("results/")?],
    ///     camino::Utf8Path::new("./artefacts/run-1"),
    /// )?;
    /// assert!(request.destination().is_absolute());
    /// # Ok::<(), mriya::collect::CollectSpecError>(())
    /// ```
    pub fn new(paths: Vec<CollectPath>, destination: &Utf8Path) -> Result<Self, CollectSpecError> {
        validate_path_set(&paths)?;
        let canonical = prepare_destination(destination)?;
        Ok(Self {
            paths,
            destination: canonical,
        })
    }

    /// Returns the validated paths in declaration order.
    #[must_use]
    pub fn paths(&self) -> &[CollectPath] { &self.paths }

    /// Returns the canonical absolute destination directory.
    #[must_use]
    pub fn destination(&self) -> &Utf8Path { &self.destination }

    /// Returns the staging directory under the destination.
    #[must_use]
    pub fn staging_directory(&self) -> Utf8PathBuf { self.destination.join(STAGING_DIRECTORY_NAME) }

    /// Returns the manifest path under the destination.
    #[must_use]
    pub fn manifest_path(&self) -> Utf8PathBuf { self.destination.join(MANIFEST_FILE_NAME) }
}

/// Rejects duplicate and nested paths while preserving declaration order.
fn validate_path_set(paths: &[CollectPath]) -> Result<(), CollectSpecError> {
    for (index, first) in paths.iter().enumerate() {
        for second in paths.iter().skip(index + 1) {
            let first_components: Vec<&str> = first.components().collect();
            let second_components: Vec<&str> = second.components().collect();
            if first_components == second_components {
                return Err(CollectSpecError::Duplicate {
                    path: first.normalized.clone(),
                });
            }
            if is_prefix(&first_components, &second_components) {
                return Err(CollectSpecError::Nested {
                    outer: first.normalized.clone(),
                    inner: second.normalized.clone(),
                });
            }
            if is_prefix(&second_components, &first_components) {
                return Err(CollectSpecError::Nested {
                    outer: second.normalized.clone(),
                    inner: first.normalized.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Returns whether `prefix` is a leading component sequence of `path`.
fn is_prefix(prefix: &[&str], path: &[&str]) -> bool {
    prefix.len() < path.len() && path.iter().zip(prefix).all(|(a, b)| a == b)
}

/// Resolves, creates and validates the destination, returning its canonical
/// absolute path.
fn prepare_destination(destination: &Utf8Path) -> Result<Utf8PathBuf, CollectSpecError> {
    let absolute = absolute_destination(destination)?;
    Dir::create_ambient_dir_all(&absolute, ambient_authority()).map_err(|err| {
        CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    let directory = Dir::open_ambient_dir(&absolute, ambient_authority()).map_err(|err| {
        CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        }
    })?;
    ensure_empty(&directory, destination)?;
    canonical_destination(&absolute, destination)
}

/// Makes a relative destination absolute against the process working directory.
fn absolute_destination(destination: &Utf8Path) -> Result<Utf8PathBuf, CollectSpecError> {
    if destination.is_absolute() {
        return Ok(destination.to_path_buf());
    }
    let raw_cwd = std::env::current_dir().map_err(|err| CollectSpecError::WorkingDirectory {
        message: err.to_string(),
    })?;
    let cwd =
        Utf8PathBuf::from_path_buf(raw_cwd).map_err(|path| CollectSpecError::WorkingDirectory {
            message: format!("working directory is not UTF-8: {}", path.display()),
        })?;
    Ok(cwd.join(destination))
}

/// Rejects a destination that already holds entries.
fn ensure_empty(directory: &Dir, destination: &Utf8Path) -> Result<(), CollectSpecError> {
    let mut entries = directory
        .entries()
        .map_err(|err| CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        })?;
    match entries.next() {
        None => Ok(()),
        Some(Err(err)) => Err(CollectSpecError::DestinationIo {
            path: destination.to_path_buf(),
            message: err.to_string(),
        }),
        Some(Ok(_)) => Err(CollectSpecError::DestinationNotEmpty {
            path: destination.to_path_buf(),
        }),
    }
}

/// Returns the canonical absolute path of an existing `absolute` directory.
fn canonical_destination(
    absolute: &Utf8Path,
    original: &Utf8Path,
) -> Result<Utf8PathBuf, CollectSpecError> {
    let io_error = |err: io::Error| CollectSpecError::DestinationIo {
        path: original.to_path_buf(),
        message: err.to_string(),
    };
    let root = Dir::open_ambient_dir("/", ambient_authority()).map_err(io_error)?;
    let relative = absolute
        .strip_prefix("/")
        .map_err(|_| io_error(io::Error::other("destination is not rooted at `/`")))?;
    if relative.as_str().is_empty() {
        return Ok(Utf8PathBuf::from("/"));
    }
    let canonical = root.canonicalize(relative).map_err(io_error)?;
    if canonical.as_str() == "." {
        return Ok(Utf8PathBuf::from("/"));
    }
    Ok(Utf8PathBuf::from(format!("/{}", canonical.as_str())))
}

#[cfg(test)]
#[path = "spec_tests.rs"]
mod tests;
