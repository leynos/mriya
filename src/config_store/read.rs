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
///
/// This is a read-only selection check, so it follows a symbolic link the way
/// the configuration loader does, including a link that points outside its
/// parent directory. The capability-based write path keeps its own symlink
/// refusal in [`read_config_if_present`] and [`super::write`].
pub(super) fn path_exists(path: &Utf8Path) -> Result<bool, ConfigStoreError> {
    match path.try_exists() {
        Ok(exists) => Ok(exists),
        Err(err) => {
            let (parent, _) = split_config_path(path)?;
            Err(ConfigStoreError::Io {
                path: parent.to_path_buf(),
                message: err.to_string(),
            })
        }
    }
}

/// Refuses a write target that is a symbolic link, without modifying it.
///
/// The read-only loader follows links, so this check exists for callers that
/// need to know a later replacement would fail before they allocate resources.
/// A missing parent or missing target is accepted; the write path creates it.
///
/// # Errors
///
/// Returns [`ConfigStoreError::Symlinked`] when the target is a link, or
/// [`ConfigStoreError::Io`] when its metadata cannot be inspected.
pub(super) fn refuse_symlink_target(path: &Utf8Path) -> Result<(), ConfigStoreError> {
    let (parent, file_name) = split_config_path(path)?;
    let dir = match Dir::open_ambient_dir(parent, ambient_authority()) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(ConfigStoreError::Io {
                path: parent.to_path_buf(),
                message: err.to_string(),
            });
        }
    };
    match dir.symlink_metadata(file_name) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(ConfigStoreError::Symlinked {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ConfigStoreError::Io {
            path: path.to_path_buf(),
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
    let (parent, _) = split_config_path(path)?;
    // Check the parent first so a missing directory is reported as the parent
    // rather than as a missing file. Opening the file itself through ambient
    // authority is what follows a symbolic link outside its parent directory,
    // matching the loader's read-only selection behaviour.
    Dir::open_ambient_dir(parent, ambient_authority()).map_err(|err| ConfigStoreError::Io {
        path: parent.to_path_buf(),
        message: err.to_string(),
    })?;
    let mut file = match cap_std::fs_utf8::File::open_ambient(path, ambient_authority()) {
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
