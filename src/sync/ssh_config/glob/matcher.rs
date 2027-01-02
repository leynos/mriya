//! Component matching for system SSH include globbing.
//!
//! Each wildcard path component is matched against one directory entry name
//! with the simple `*`, `?` and `[...]` patterns `glob(3)` accepts. The
//! matcher backtracks over `*` so a pattern such as `*.conf` matches any
//! suffix, and a leading dot is matched only when the pattern names one.

use super::{class::NamedClass, pattern::Component};

/// A wildcard component that selects directory entries by name.
pub(super) struct EntryFilter {
    /// Pattern characters the entry name must match.
    pattern: ComponentPattern,
    /// Whether the pattern names a leading dot and so may match hidden entries.
    matches_dot: bool,
}

impl EntryFilter {
    /// Builds a filter for one glob component.
    pub(super) fn new(component: &Component) -> Self {
        Self {
            pattern: ComponentPattern::new(component.as_str()),
            matches_dot: component.starts_with_dot(),
        }
    }

    /// Reports whether the sorted directory entry `name` is a candidate match.
    pub(super) fn accepts(&self, name: &str) -> bool {
        if !self.matches_dot && name.starts_with('.') {
            return false;
        }
        let candidate = Name::new(name);
        self.pattern.matches(&candidate)
    }
}

/// A glob component pattern with backtracking match helpers.
struct ComponentPattern {
    /// Pattern characters.
    chars: Vec<char>,
}

impl ComponentPattern {
    /// Wraps the characters of one glob component.
    fn new(component: &str) -> Self {
        Self {
            chars: component.chars().collect(),
        }
    }
}

/// A text being matched against a component pattern.
struct Name {
    /// Name characters being compared.
    chars: Vec<char>,
}

impl Name {
    /// Wraps the characters of one path component.
    fn new(name: &str) -> Self {
        Self {
            chars: name.chars().collect(),
        }
    }
}

/// One position in a pattern and its text during backtracking.
#[derive(Clone, Copy, Debug, Default)]
struct MatchPosition {
    /// Next pattern character to inspect.
    pattern: usize,
    /// Next name character to inspect.
    name: usize,
}

/// One member of a bracket expression.
#[derive(Clone, Copy, Debug)]
enum ClassElement {
    /// A POSIX named class such as `[:digit:]`.
    Named(NamedClass),
    /// A literal collating element value.
    Literal(char),
}

impl ClassElement {
    /// Reports whether the element contains `character`.
    const fn contains(self, character: char) -> bool {
        match self {
            Self::Named(class) => class.contains(character),
            Self::Literal(value) => value == character,
        }
    }

    /// Returns the literal character of this element, if it is literal.
    const fn literal(self) -> Option<char> {
        match self {
            Self::Literal(value) => Some(value),
            Self::Named(_) => None,
        }
    }
}

/// A cursor into the pattern characters while scanning one bracket expression.
#[derive(Clone, Copy, Debug)]
struct ClassCursor {
    /// Next pattern character to read.
    index: usize,
}

impl ClassCursor {
    /// Starts scanning at `index`.
    const fn new(index: usize) -> Self { Self { index } }
}

/// One element read from a bracket expression, with the index after it.
#[derive(Clone, Copy, Debug)]
struct ScannedElement {
    /// The element itself.
    element: ClassElement,
    /// Pattern index after the element.
    next: usize,
}

/// The outcome of trying to read one bracket-expression element.
#[derive(Clone, Copy, Debug)]
enum ClassRead {
    /// A class member was read.
    Element(ScannedElement),
    /// The text does not start a named or delimited element, so the caller
    /// should read a literal character instead.
    Literal,
    /// The bracket expression is malformed and must match nothing.
    Invalid,
}

impl ComponentPattern {
    /// Reports whether `name` matches this component pattern.
    fn matches(&self, name: &Name) -> bool { self.match_at(MatchPosition::default(), name) }

    /// Backtracking matcher from `position`.
    fn match_at(&self, position: MatchPosition, name: &Name) -> bool {
        let Some(&token) = self.chars.get(position.pattern) else {
            return position.name == name.chars.len();
        };
        if token == '*' {
            return self.match_star(position, name);
        }
        let Some(&character) = name.chars.get(position.name) else {
            return false;
        };
        match token {
            '?' => self.advance(position, name),
            '[' => self
                .match_class(position, character)
                .is_some_and(|(matched, next)| matched && self.match_at(next, name)),
            '\\' => self.match_escaped(position, character) && self.advance_escaped(position, name),
            _ => token == character && self.advance(position, name),
        }
    }

    /// Continues matching one character later in both pattern and name.
    fn advance(&self, position: MatchPosition, name: &Name) -> bool {
        self.match_at(
            MatchPosition {
                pattern: position.pattern + 1,
                name: position.name + 1,
            },
            name,
        )
    }

    /// Continues after an escaped literal pair: both the backslash and the
    /// escaped pattern character are consumed together.
    fn advance_escaped(&self, position: MatchPosition, name: &Name) -> bool {
        self.match_at(
            MatchPosition {
                pattern: position.pattern + 2,
                name: position.name + 1,
            },
            name,
        )
    }

    /// Matches a `*` by trying every remaining length of the name.
    fn match_star(&self, position: MatchPosition, name: &Name) -> bool {
        let next_pattern = position.pattern + 1;
        (position.name..=name.chars.len()).any(|name_index| {
            self.match_at(
                MatchPosition {
                    pattern: next_pattern,
                    name: name_index,
                },
                name,
            )
        })
    }

    /// Reports whether the pattern escapes `character` one step ahead.
    fn match_escaped(&self, position: MatchPosition, character: char) -> bool {
        self.chars
            .get(position.pattern + 1)
            .is_some_and(|&escaped| escaped == character)
    }

    /// Matches a `[...]` character class at `position` and returns the next
    /// position after the closing bracket.
    fn match_class(
        &self,
        position: MatchPosition,
        character: char,
    ) -> Option<(bool, MatchPosition)> {
        let mut start = position.pattern + 1;
        let negated = self
            .chars
            .get(start)
            .is_some_and(|ch| matches!(ch, '!' | '^'));
        if negated {
            start += 1;
        }
        let (matched, end) = self.scan_class(start, character)?;
        Some((
            matched != negated,
            MatchPosition {
                pattern: end,
                name: position.name + 1,
            },
        ))
    }

    /// Scans class members from `start` until the closing `]`, returning
    /// whether `character` matched and the index after the closing bracket.
    ///
    /// A malformed bracket expression, including an unknown `[:name:]` class,
    /// returns `None`, which glibc `fnmatch` treats as a non-match rather than
    /// as literal text.
    fn scan_class(&self, start: usize, character: char) -> Option<(bool, usize)> {
        let mut cursor = ClassCursor::new(start);
        let mut matched = false;
        let mut first = true;
        while let Some(token) = self.chars.get(cursor.index).copied() {
            if token == ']' && !first {
                return Some((matched, cursor.index + 1));
            }
            first = false;
            let ClassRead::Element(scanned) = self.read_element(cursor) else {
                return None;
            };
            let (hit, after) = self.match_element(scanned, character);
            matched |= hit;
            cursor.index = after;
        }
        None
    }

    /// Reads one class member at `cursor`, advancing past it.
    ///
    /// Reads a POSIX `[:name:]` class, a collating or equivalence element such
    /// as `[.a.]` or `[=a=]`, or a literal character. An unknown named class
    /// or unterminated element yields [`ClassRead::Invalid`], so the whole
    /// bracket fails instead of matching literal text.
    fn read_element(&self, cursor: ClassCursor) -> ClassRead {
        let Some(&token) = self.chars.get(cursor.index) else {
            return ClassRead::Invalid;
        };
        if token == '[' {
            match self.read_named_class(cursor) {
                ClassRead::Literal => {}
                other => return other,
            }
            match self.read_delimited_element(cursor) {
                ClassRead::Literal => {}
                other => return other,
            }
        }
        if token == '\\' {
            let Some(&value) = self.chars.get(cursor.index + 1) else {
                return ClassRead::Invalid;
            };
            return ClassRead::Element(ScannedElement {
                element: ClassElement::Literal(value),
                next: cursor.index + 2,
            });
        }
        ClassRead::Element(ScannedElement {
            element: ClassElement::Literal(token),
            next: cursor.index + 1,
        })
    }

    /// Reads a `[:name:]` POSIX class starting at `cursor`.
    fn read_named_class(&self, cursor: ClassCursor) -> ClassRead {
        if self.chars.get(cursor.index + 1) != Some(&':') {
            return ClassRead::Literal;
        }
        let name_start = cursor.index + 2;
        let close = self.find_class_close(name_start, ':');
        let Some(end) = close else {
            return ClassRead::Invalid;
        };
        let Some(name_chars) = self.chars.get(name_start..end) else {
            return ClassRead::Invalid;
        };
        let name: String = name_chars.iter().collect();
        let Some(class) = NamedClass::parse(&name) else {
            return ClassRead::Invalid;
        };
        ClassRead::Element(ScannedElement {
            element: ClassElement::Named(class),
            next: end + 2,
        })
    }

    /// Reads a `[.x.]` collating or `[=x=]` equivalence element at `cursor`.
    fn read_delimited_element(&self, cursor: ClassCursor) -> ClassRead {
        let Some(&delimiter) = self.chars.get(cursor.index + 1) else {
            return ClassRead::Literal;
        };
        if delimiter != '.' && delimiter != '=' {
            return ClassRead::Literal;
        }
        let body_start = cursor.index + 2;
        let close = self.find_class_close(body_start, delimiter);
        let Some(end) = close else {
            return ClassRead::Invalid;
        };
        let Some(body) = self.chars.get(body_start..end) else {
            return ClassRead::Invalid;
        };
        let [value] = body else {
            return ClassRead::Invalid;
        };
        ClassRead::Element(ScannedElement {
            element: ClassElement::Literal(*value),
            next: end + 2,
        })
    }

    /// Finds the first `delimiter` immediately followed by `]` at or after
    /// `start`, returning the delimiter's index.
    fn find_class_close(&self, start: usize, delimiter: char) -> Option<usize> {
        self.chars
            .get(start..)?
            .windows(2)
            .position(|pair| matches!(pair, [first, ']'] if *first == delimiter))
            .map(|offset| start + offset)
    }

    /// Matches one scanned class element, expanding a `low-high` range when
    /// the following characters are `-` plus another literal member, and
    /// returns whether it hit and the index after the element or range.
    fn match_element(&self, scanned: ScannedElement, character: char) -> (bool, usize) {
        let after = scanned.next;
        let is_range = scanned.element.literal().is_some()
            && self.chars.get(after) == Some(&'-')
            && self
                .chars
                .get(after + 1)
                .is_some_and(|&next_ch| next_ch != ']');
        if !is_range {
            return (scanned.element.contains(character), after);
        }
        let Some(low) = scanned.element.literal() else {
            return (scanned.element.contains(character), after);
        };
        let high_cursor = ClassCursor::new(after + 1);
        let ClassRead::Element(high) = self.read_element(high_cursor) else {
            return (low == character, after);
        };
        let Some(high_value) = high.element.literal() else {
            return (low == character, after);
        };
        (character >= low && character <= high_value, high.next)
    }
}
