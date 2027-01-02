//! Parsed system SSH include patterns.
//!
//! A pattern is split once into its root and path components so recursive
//! expansion does not re-parse the original text at every directory level.
//! Literal paths are kept verbatim so a non-wildcard include still names the
//! exact spelling OpenSSH was given.

use camino::Utf8PathBuf;

/// One non-empty path component of an include pattern.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Component(String);

impl Component {
    /// Wraps one component's text.
    pub(super) fn new(text: &str) -> Self { Self(text.to_owned()) }

    /// Returns the component text.
    pub(super) const fn as_str(&self) -> &str { self.0.as_str() }

    /// Reports whether the component contains an unescaped glob
    /// metacharacter.
    ///
    /// A backslash escapes the next character, so `foo\?` and `foo\*` are
    /// literal names rather than wildcards, matching `glob(3)`.
    pub(super) fn has_meta(&self) -> bool {
        let mut characters = self.0.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                characters.next();
                continue;
            }
            if matches!(character, '*' | '?' | '[') {
                return true;
            }
        }
        false
    }

    /// Returns the component with glob escapes removed, for a literal path.
    pub(super) fn unescaped(&self) -> String {
        let mut text = String::with_capacity(self.0.len());
        let mut characters = self.0.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                let escaped = characters.next().unwrap_or('\\');
                text.push(escaped);
                continue;
            }
            text.push(character);
        }
        text
    }

    /// Reports whether the component names a leading dot.
    pub(super) fn starts_with_dot(&self) -> bool { self.unescaped().starts_with('.') }
}

/// One parsed include pattern.
pub(super) struct GlobPattern {
    /// Directory the first component is resolved beneath.
    root: Utf8PathBuf,
    /// Non-empty path components in order.
    components: Vec<Component>,
    /// Whether any component contains a glob metacharacter.
    wildcard: bool,
}

impl GlobPattern {
    /// Parses `pattern` into a root and ordered components.
    pub(super) fn parse(pattern: &str) -> Self {
        let root = if pattern.starts_with('/') {
            Utf8PathBuf::from("/")
        } else {
            Utf8PathBuf::from(".")
        };
        let components: Vec<Component> = pattern
            .split('/')
            .filter(|component| !component.is_empty())
            .map(Component::new)
            .collect();
        let wildcard = components.iter().any(Component::has_meta);
        Self {
            root,
            components,
            wildcard,
        }
    }

    /// Returns whether any component needs glob expansion.
    pub(super) const fn has_wildcard(&self) -> bool { self.wildcard }

    /// Returns the directory the first component resolves beneath.
    pub(super) fn root(&self) -> Utf8PathBuf { self.root.clone() }

    /// Returns the parsed non-empty components in order.
    pub(super) fn components(&self) -> &[Component] { &self.components }
}
