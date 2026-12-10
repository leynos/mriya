//! Reading the configuration document and its volume setting.

use std::io::{self, Read};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use ortho_config::toml;

use super::ConfigStoreError;

/// Splits `path` into its directory (`.` when there is none) and file name.
///
/// Capability-based filesystem access opens the directory first and then
/// refers to the file by name.
///
/// # Errors
///
/// Returns `InvalidStructure` when `path` has no file name.
pub(super) fn split_config_path(path: &Utf8Path) -> Result<(&Utf8Path, &str), ConfigStoreError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_str().is_empty())
        .unwrap_or_else(|| Utf8Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| ConfigStoreError::InvalidStructure {
            path: path.to_path_buf(),
            message: String::from("configuration file path is missing a filename"),
        })?;
    Ok((parent, file_name))
}

/// Reports whether `path` exists, treating a missing parent directory as
/// absence rather than an error.
pub(super) fn path_exists(path: &Utf8Path) -> Result<bool, ConfigStoreError> {
    let (parent, file_name) = split_config_path(path)?;

    match Dir::open_ambient_dir(parent, ambient_authority()) {
        Ok(dir) => dir
            .try_exists(file_name)
            .map_err(|err| ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(ConfigStoreError::Io {
            path: parent.to_path_buf(),
            message: err.to_string(),
        }),
    }
}

/// Reads the configuration file, or `None` when it does not exist.
///
/// A symbolic link is refused: the write path replaces the directory entry,
/// which would turn the link into a regular file. Read-only lookups that must
/// match the loader's behaviour use [`read_config_following_links`] instead.
pub(super) fn read_config_if_present(path: &Utf8Path) -> Result<Option<String>, ConfigStoreError> {
    let (parent, file_name) = split_config_path(path)?;
    let dir =
        Dir::open_ambient_dir(parent, ambient_authority()).map_err(|err| ConfigStoreError::Io {
            path: parent.to_path_buf(),
            message: err.to_string(),
        })?;
    // A link can point outside the confined directory, in which case the read
    // fails generically; report the link itself so the user knows to point the
    // configuration path at the real file.
    if dir
        .symlink_metadata(file_name)
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return Err(ConfigStoreError::Symlinked {
            path: path.to_path_buf(),
        });
    }
    match dir.read_to_string(file_name) {
        Ok(contents) => Ok(Some(contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }),
    }
}

/// Reads the configuration file through any symbolic link, or `None` when it
/// does not exist.
///
/// The loader resolves the selected path before reading it, so a link that
/// points outside its own directory is still followed. This read-only lookup
/// does the same; the write path keeps [`read_config_if_present`]'s refusal
/// because a rename would replace the link rather than update its referent.
pub(super) fn read_config_if_present_following_links(
    path: &Utf8Path,
) -> Result<Option<String>, ConfigStoreError> {
    let (parent, file_name) = split_config_path(path)?;
    // Opening the directory first is what lets a missing parent be named in the
    // error: `File::open_ambient` would report the file as "not found", hiding
    // which directory is actually absent. Only an absent *file* is `None`.
    let dir =
        Dir::open_ambient_dir(parent, ambient_authority()).map_err(|err| ConfigStoreError::Io {
            path: parent.to_path_buf(),
            message: err.to_string(),
        })?;
    // A capability-based read follows a symbolic link within the directory, and
    // a link pointing outside it fails; either way the loader's selected file
    // is what gets read, which is the behaviour a read-only lookup must match.
    let mut file = match dir.open(file_name) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ConfigStoreError::Io {
                path: path.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|err| ConfigStoreError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
    Ok(Some(contents))
}

/// Reads the whole configuration file as text, following any symbolic link.
pub(super) fn read_config_following_links(path: &Utf8Path) -> Result<String, ConfigStoreError> {
    read_config_if_present_following_links(path)?.ok_or_else(|| missing_config_error(path))
}

/// Reports that a required configuration file is absent.
fn missing_config_error(path: &Utf8Path) -> ConfigStoreError {
    ConfigStoreError::Io {
        path: path.to_path_buf(),
        message: String::from("configuration file does not exist"),
    }
}

/// Parses `contents` as TOML, treating blank content as an empty table so a
/// new file can be created from scratch.
pub(super) fn parse_toml(path: &Utf8Path, contents: &str) -> Result<toml::Value, ConfigStoreError> {
    if contents.trim().is_empty() {
        return Ok(toml::Value::Table(toml::value::Table::new()));
    }

    toml::from_str(contents).map_err(|err| ConfigStoreError::Parse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })
}
