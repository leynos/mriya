//! Validation of the collection request.
//!
//! A collection request names relative paths inside the remote workspace and
//! a local destination directory. Validation happens before any instance is
//! created, so an unsafe path or a non-empty destination is reported without
//! spending money. Paths are compared ASCII case-insensitively so two
//! declarations that alias on a case-insensitive filesystem cannot overwrite
//! each other, and reserved names are matched the same way. The destination is
//! prepared by [`super::destination`] and stored as a canonical absolute path,
//! so a local operand containing `:` is never mistaken for a remote rsync
//! operand.

use camino::{Utf8Path, Utf8PathBuf};

use super::{CollectSpecError, destination::prepare_destination};

/// Staging directory, relative to the destination, used to fetch digest
/// listings before parsing.
pub const STAGING_DIRECTORY_NAME: &str = ".mriya-collect";

/// File name of the run manifest, relative to the destination.
pub const MANIFEST_FILE_NAME: &str = "mriya-manifest.json";

/// A validated relative path below the remote workspace.
///
/// Trailing slashes are stripped and a leading `./` is removed, so `results/`
/// and `./results` both name the directory `results`. The normalized path is
/// guaranteed to be non-empty, relative, free of `.` and `..` components,
/// ASCII control characters and backslashes, not begin with `-`, and not start
/// with a reserved name. Wildcard metacharacters (`*`, `?`, `[`) are accepted
/// and escaped by the transfer.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CollectPath {
    /// The normalized relative path.
    normalized: String,
}

impl CollectPath {
    /// Validates and normalizes `raw` into a [`CollectPath`].
    ///
    /// # Parameters
    /// - `raw`: the relative path supplied by the caller.
    ///
    /// # Returns
    /// The normalized path, with trailing slashes and a leading `./` removed.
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
        let validator = PathValidator { raw };
        validator.check_lexical()?;
        let normalized = validator.normalize();
        if normalized.is_empty() || normalized == "." {
            return Err(CollectSpecError::EmptyPath);
        }
        validator.validate_components(&normalized)?;
        if normalized.starts_with('-') {
            return Err(CollectSpecError::LeadingDash {
                path: raw.to_owned(),
            });
        }
        validator.validate_reserved(&normalized)?;

        Ok(Self { normalized })
    }

    /// Returns the normalized relative path.
    ///
    /// # Returns
    /// The normalized path as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str { &self.normalized }

    /// Returns the path's components in order.
    fn components(&self) -> impl Iterator<Item = &str> { self.normalized.split('/') }

    /// Returns the path as a `Utf8Path`.
    ///
    /// # Returns
    /// A borrowed `Utf8Path` for the normalized path.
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

/// Validates one raw path declaration against the normalization rules.
struct PathValidator<'a> {
    /// The declaration exactly as supplied, preserved in errors.
    raw: &'a str,
}

impl PathValidator<'_> {
    /// Rejects control characters, absolute paths and backslashes.
    fn check_lexical(&self) -> Result<(), CollectSpecError> {
        if self.raw.chars().any(is_control_character) {
            return Err(CollectSpecError::ControlCharacter {
                path: self.raw.to_owned(),
            });
        }
        if self.raw.starts_with('/') {
            return Err(CollectSpecError::AbsolutePath {
                path: self.raw.to_owned(),
            });
        }
        if self.raw.contains('\\') {
            return Err(CollectSpecError::Backslash {
                path: self.raw.to_owned(),
            });
        }
        Ok(())
    }

    /// Strips trailing slashes and leading `./` segments from `raw`.
    fn normalize(&self) -> String {
        let trimmed = self.raw.trim_end_matches('/');
        let mut rest = trimmed;
        while let Some(stripped) = rest.strip_prefix("./") {
            rest = stripped;
        }
        rest.to_owned()
    }

    /// Rejects `.`, `..` and empty components.
    fn validate_components(&self, normalized: &str) -> Result<(), CollectSpecError> {
        for component in normalized.split('/') {
            if component == ".." {
                return Err(CollectSpecError::ParentComponent {
                    path: self.raw.to_owned(),
                });
            }
            if component.is_empty() || component == "." {
                return Err(CollectSpecError::InvalidComponent {
                    path: self.raw.to_owned(),
                });
            }
        }
        Ok(())
    }

    /// Rejects a first component reserved for Mriya's own files.
    ///
    /// The comparison is ASCII case-insensitive so `.MRIYA-COLLECT` cannot alias
    /// the staging directory on a case-insensitive filesystem.
    fn validate_reserved(&self, normalized: &str) -> Result<(), CollectSpecError> {
        let first = normalized.split('/').next().unwrap_or(normalized);
        let reserved = if first.eq_ignore_ascii_case(MANIFEST_FILE_NAME) {
            Some(MANIFEST_FILE_NAME)
        } else if first.eq_ignore_ascii_case(STAGING_DIRECTORY_NAME) {
            Some(STAGING_DIRECTORY_NAME)
        } else {
            None
        };
        if let Some(name) = reserved {
            return Err(CollectSpecError::ReservedName {
                path: self.raw.to_owned(),
                name: name.to_owned(),
            });
        }
        Ok(())
    }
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
    /// # Parameters
    /// - `paths`: the validated paths to collect, in declaration order.
    /// - `destination`: the local directory to receive the files; it is created when absent and
    ///   must be empty when present.
    ///
    /// # Returns
    /// The request with the destination stored as a canonical absolute path.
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
    ///
    /// # Returns
    /// The declared paths, normalized and in the order supplied.
    #[must_use]
    pub fn paths(&self) -> &[CollectPath] { &self.paths }

    /// Returns the canonical absolute destination directory.
    ///
    /// # Returns
    /// The prepared destination as a canonical absolute path.
    #[must_use]
    pub fn destination(&self) -> &Utf8Path { &self.destination }

    /// Returns the staging directory under the destination.
    ///
    /// # Returns
    /// The hidden directory used to fetch digest listings.
    #[must_use]
    pub fn staging_directory(&self) -> Utf8PathBuf { self.destination.join(STAGING_DIRECTORY_NAME) }

    /// Returns the manifest path under the destination.
    ///
    /// # Returns
    /// The path of `mriya-manifest.json` beneath the destination.
    #[must_use]
    pub fn manifest_path(&self) -> Utf8PathBuf { self.destination.join(MANIFEST_FILE_NAME) }
}

/// Rejects duplicate and nested paths while preserving declaration order.
///
/// Components are compared ASCII case-insensitively so `Results` and `results`
/// cannot overwrite each other on a case-insensitive filesystem.
fn validate_path_set(paths: &[CollectPath]) -> Result<(), CollectSpecError> {
    for (index, first) in paths.iter().enumerate() {
        for second in paths.iter().skip(index + 1) {
            let first_components: Vec<String> = lowered_components(first);
            let second_components: Vec<String> = lowered_components(second);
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

/// Returns a path's components in ASCII lowercase for case-insensitive
/// comparison.
fn lowered_components(path: &CollectPath) -> Vec<String> {
    path.components().map(str::to_ascii_lowercase).collect()
}

/// Returns whether `prefix` is a leading component sequence of `path`.
fn is_prefix(prefix: &[String], path: &[String]) -> bool {
    prefix.len() < path.len() && path.iter().zip(prefix).all(|(a, b)| a == b)
}

#[cfg(test)]
#[path = "spec_tests.rs"]
mod tests;
