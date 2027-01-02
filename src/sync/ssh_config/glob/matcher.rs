//! Component matching for system SSH include globbing.
//!
//! Each wildcard path component is matched against one directory entry name
//! with the simple `*`, `?` and `[...]` patterns `glob(3)` accepts. The
//! matcher backtracks over `*` so a pattern such as `*.conf` matches any
//! suffix, and a leading dot is matched only when the pattern names one.

use super::pattern::Component;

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

/// One character read from a character class, with the index after it.
#[derive(Clone, Copy, Debug)]
struct ClassChar {
    /// Literal or escaped character.
    value: char,
    /// Index after the character.
    next: usize,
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
            '\\' => self.match_escaped(position, character) && self.advance(position, name),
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
    fn scan_class(&self, start: usize, character: char) -> Option<(bool, usize)> {
        let mut index = start;
        let mut matched = false;
        let mut first = true;
        while let Some(&token) = self.chars.get(index) {
            if token == ']' && !first {
                return Some((matched, index + 1));
            }
            first = false;
            let low = self.class_char(index)?;
            let (hit, after) = self.match_class_range(low, character);
            matched |= hit;
            index = after;
        }
        None
    }

    /// Matches one class member, either a single character or a `low-high`
    /// range, and returns whether it hit and the index after the member.
    fn match_class_range(&self, low: ClassChar, character: char) -> (bool, usize) {
        let is_range = self.chars.get(low.next) == Some(&'-')
            && self
                .chars
                .get(low.next + 1)
                .is_some_and(|&next_ch| next_ch != ']');
        if !is_range {
            return (character == low.value, low.next);
        }
        let Some(high) = self.class_char(low.next + 1) else {
            return (character == low.value, low.next);
        };
        (character >= low.value && character <= high.value, high.next)
    }

    /// Reads one literal or backslash-escaped character from a class.
    fn class_char(&self, index: usize) -> Option<ClassChar> {
        let token = *self.chars.get(index)?;
        if token == '\\' {
            let value = *self.chars.get(index + 1)?;
            return Some(ClassChar {
                value,
                next: index + 2,
            });
        }
        Some(ClassChar {
            value: token,
            next: index + 1,
        })
    }
}
