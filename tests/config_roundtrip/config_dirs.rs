//! Platform-separated `XDG_CONFIG_DIRS` encoding for the configuration fixture.

/// Encodes one directory as an `XDG_CONFIG_DIRS` list.
///
/// The list is platform-separated. Unix refuses an entry containing a colon;
/// Windows quotes a semicolon so `split_paths` still reads it as one entry.
pub(super) fn config_dirs_for(dir: &std::path::Path) -> Result<std::ffi::OsString, String> {
    std::env::join_paths([dir])
        .map_err(|error| format!("XDG_CONFIG_DIRS cannot encode {}: {error}", dir.display()))
}

/// A Unix list separator cannot appear inside a fixture path.
#[cfg(unix)]
#[test]
fn config_dirs_refuse_the_platform_separator() {
    let path = std::path::Path::new(":");
    assert!(
        config_dirs_for(path).is_err(),
        "a path containing the list separator must be refused"
    );
}

/// A Windows drive path contains a colon, which is not the list separator
/// there, so it is accepted unchanged.
#[cfg(windows)]
#[test]
fn config_dirs_accept_a_windows_drive_path() {
    let path = std::path::Path::new(r"C:\Temp\mriya");
    let encoded = config_dirs_for(path).expect("a drive path has no list separator");
    assert_eq!(
        encoded,
        std::ffi::OsString::from(r"C:\Temp\mriya"),
        "a Windows drive path must round-trip unchanged"
    );
}

/// A semicolon inside a Windows entry is quoted, not treated as a separator.
#[cfg(windows)]
#[test]
fn config_dirs_round_trip_a_windows_semicolon_path() {
    let path = std::path::Path::new(r"C:\Temp;outside");
    let encoded = config_dirs_for(path).expect("the Windows list encoding quotes a semicolon");
    let decoded = std::env::split_paths(&encoded).collect::<Vec<_>>();
    assert_eq!(
        decoded,
        vec![std::path::PathBuf::from(r"C:\Temp;outside")],
        "a semicolon inside a Windows entry must round-trip as one path"
    );
}
