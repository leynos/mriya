//! POSIX character-class matching for system SSH include globs.
//!
//! OpenSSH expands `Include` arguments with `glob(3)`, whose `[...]` brackets
//! also accept `[:name:]` classes such as `[[:digit:]]`. A bracket expression
//! parser that treats a named class as literal characters selects the wrong
//! files, so each recognized class is matched by its ASCII membership here.
//! Unknown or malformed classes are never treated as a match, mirroring
//! glibc `fnmatch` where `[[:bogus:]]` selects nothing.

/// A named POSIX character class inside a bracket expression.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NamedClass {
    /// `[:alnum:]`: ASCII letters and digits.
    Alnum,
    /// `[:alpha:]`: ASCII letters.
    Alpha,
    /// `[:blank:]`: space and tab.
    Blank,
    /// `[:cntrl:]`: ASCII control characters.
    Cntrl,
    /// `[:digit:]`: ASCII decimal digits.
    Digit,
    /// `[:graph:]`: printable characters except space.
    Graph,
    /// `[:lower:]`: ASCII lowercase letters.
    Lower,
    /// `[:print:]`: printable characters including space.
    Print,
    /// `[:punct:]`: printable non-alphanumeric characters.
    Punct,
    /// `[:space:]`: whitespace characters.
    Space,
    /// `[:upper:]`: ASCII uppercase letters.
    Upper,
    /// `[:xdigit:]`: ASCII hexadecimal digits.
    Xdigit,
}

impl NamedClass {
    /// Parses `name` as a POSIX bracket class name.
    ///
    /// Returns `None` for an unknown name, which makes the enclosing bracket
    /// expression fail to match rather than matching the literal text.
    pub(super) fn parse(name: &str) -> Option<Self> {
        match name {
            "alnum" => Some(Self::Alnum),
            "alpha" => Some(Self::Alpha),
            "blank" => Some(Self::Blank),
            "cntrl" => Some(Self::Cntrl),
            "digit" => Some(Self::Digit),
            "graph" => Some(Self::Graph),
            "lower" => Some(Self::Lower),
            "print" => Some(Self::Print),
            "punct" => Some(Self::Punct),
            "space" => Some(Self::Space),
            "upper" => Some(Self::Upper),
            "xdigit" => Some(Self::Xdigit),
            _ => None,
        }
    }

    /// Reports whether `character` belongs to this class.
    pub(super) const fn contains(self, character: char) -> bool {
        match self {
            Self::Alnum => character.is_ascii_alphanumeric(),
            Self::Alpha => character.is_ascii_alphabetic(),
            Self::Blank => matches!(character, ' ' | '\t'),
            Self::Cntrl => is_ascii_control(character),
            Self::Digit => character.is_ascii_digit(),
            Self::Graph => is_ascii_graph(character),
            Self::Lower => character.is_ascii_lowercase(),
            Self::Print => is_ascii_print(character),
            Self::Punct => is_ascii_punctuation(character),
            Self::Space => is_ascii_space(character),
            Self::Upper => character.is_ascii_uppercase(),
            Self::Xdigit => character.is_ascii_hexdigit(),
        }
    }
}

/// Reports whether `character` is an ASCII control character.
const fn is_ascii_control(character: char) -> bool {
    let code = character as u32;
    code < 0x20 || code == 0x7f
}

/// Reports whether `character` is an ASCII graphic character.
const fn is_ascii_graph(character: char) -> bool {
    let code = character as u32;
    code >= 0x21 && code <= 0x7e
}

/// Reports whether `character` is an ASCII printable character including
/// space.
const fn is_ascii_print(character: char) -> bool {
    let code = character as u32;
    code >= 0x20 && code <= 0x7e
}

/// Reports whether `character` is ASCII punctuation.
const fn is_ascii_punctuation(character: char) -> bool {
    is_ascii_graph(character) && !character.is_ascii_alphanumeric()
}

/// Reports whether `character` is an ASCII whitespace character.
const fn is_ascii_space(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}')
}

#[cfg(test)]
mod tests {
    //! Unit tests for the POSIX class parser.

    use super::NamedClass;

    #[test]
    fn recognizes_digit_and_alpha_classes() {
        let digit = NamedClass::parse("digit").expect("digit is a class");
        let alpha = NamedClass::parse("alpha").expect("alpha is a class");
        assert!(digit.contains('7'));
        assert!(!digit.contains('a'));
        assert!(alpha.contains('a'));
        assert!(!alpha.contains('7'));
    }

    #[test]
    fn rejects_unknown_class_names() {
        assert!(NamedClass::parse("bogus").is_none());
        assert!(NamedClass::parse("").is_none());
    }
}
