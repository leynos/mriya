//! Tokenizing Rust source down to the identifiers and punctuation import paths use.
//!
//! Comments, string literals, character literals and unrelated punctuation are
//! dropped, and raw identifiers are normalized to their identifier text.

/// Tokens that matter when reading Rust import paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Token {
    Ident(String),
    PathSep,
    OpenBrace,
    CloseBrace,
    Comma,
    Star,
    Semi,
}

/// A byte cursor over Rust source.
struct Cursor<'a> {
    /// The source text being tokenized.
    source: &'a str,
    /// Byte offset of the next unread character.
    index: usize,
}

impl<'a> Cursor<'a> {
    /// Starts a cursor at the beginning of `source`.
    const fn new(source: &'a str) -> Self { Self { source, index: 0 } }

    /// Returns whether the whole source has been read.
    fn is_done(&self) -> bool { self.index >= self.source.len() }

    /// Returns the byte at the cursor, when one remains.
    fn byte(&self) -> Option<u8> { self.bytes().get(self.index).copied() }

    /// Returns the remaining source bytes.
    fn bytes(&self) -> &'a [u8] { self.source.as_bytes() }

    /// Returns whether `needle` starts at the cursor.
    fn starts_with(&self, needle: &[u8]) -> bool {
        self.bytes()
            .get(self.index..)
            .is_some_and(|tail| tail.starts_with(needle))
    }

    /// Moves the cursor forward by `amount` bytes.
    const fn advance(&mut self, amount: usize) { self.index += amount; }

    /// Moves the cursor to the byte after the next newline.
    fn skip_line_comment(&mut self) {
        let rest = self.bytes().get(self.index..).unwrap_or_default();
        self.index = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(self.source.len(), |at| self.index + at + 1);
    }

    /// Advances past a nested block comment.
    fn skip_block_comment(&mut self) {
        self.index += 2;
        let mut depth = 1_u32;
        while self.index + 1 < self.source.len() && depth > 0 {
            if self.starts_with(b"/*") {
                depth += 1;
                self.index += 2;
            } else if self.starts_with(b"*/") {
                depth -= 1;
                self.index += 2;
            } else {
                self.index += 1;
            }
        }
    }

    /// Advances past a raw string when one starts at the cursor.
    ///
    /// Returns whether a raw string was consumed.
    fn skip_raw_string_if_present(&mut self) -> bool {
        let Some((body, hashes)) = self.raw_string_body() else {
            return false;
        };
        self.index = body;
        while self.index < self.source.len() {
            if self.byte() == Some(b'"') && self.raw_string_closes(hashes) {
                self.index += 1 + hashes;
                return true;
            }
            self.index += 1;
        }
        self.index = self.source.len();
        true
    }

    /// Returns whether `hashes` closing `#` bytes follow the opening quote.
    fn raw_string_closes(&self, hashes: usize) -> bool {
        self.bytes()
            .get(self.index + 1..self.index + 1 + hashes)
            .is_some_and(|tail| tail.iter().all(|byte| *byte == b'#'))
    }

    /// Returns the raw-string body start and hash count when one begins at the
    /// cursor.
    fn raw_string_body(&self) -> Option<(usize, usize)> {
        let bytes = self.bytes();
        let mut probe = self.index;
        if matches!(bytes.get(probe), Some(b'b' | b'c')) {
            probe += 1;
        }
        if bytes.get(probe) != Some(&b'r') {
            return None;
        }
        probe += 1;
        let hashes = bytes
            .get(probe..)?
            .iter()
            .take_while(|byte| **byte == b'#')
            .count();
        (bytes.get(probe + hashes) == Some(&b'"')).then_some((probe + hashes + 1, hashes))
    }

    /// Advances past a quoted string literal.
    fn skip_quoted_string(&mut self) {
        self.index += 1;
        while let Some(byte) = self.byte() {
            match byte {
                b'\\' => self.index += 2,
                b'"' => {
                    self.index += 1;
                    return;
                }
                _ => self.index += 1,
            }
        }
        self.index = self.source.len();
    }

    /// Advances past a character literal when one starts at the cursor.
    ///
    /// Returns whether a character literal was consumed.
    fn skip_char_if_present(&mut self) -> bool {
        if self.byte() != Some(b'\'') {
            return false;
        }
        let mut end = self.index + 1;
        if self.bytes().get(end) == Some(&b'\\') {
            end += 2;
        } else {
            end += 1;
        }
        if self.bytes().get(end) == Some(&b'\'') {
            self.index = end + 1;
            return true;
        }
        false
    }

    /// Tokenizes one identifier or punctuation mark and advances past it.
    fn tokenize_one(&mut self, tokens: &mut Vec<Token>) {
        let byte = self.byte().unwrap_or(0);
        if let Some(token) = punctuation(byte) {
            tokens.push(token);
            self.index += 1;
        } else if is_ident_start(byte) {
            self.push_identifier(tokens);
        } else {
            let width = self
                .source
                .get(self.index..)
                .and_then(|rest| rest.chars().next())
                .map_or(1, char::len_utf8);
            self.index += width;
        }
    }

    /// Pushes the identifier at the cursor, normalizing a raw `r#name` prefix.
    fn push_identifier(&mut self, tokens: &mut Vec<Token>) {
        let raw_prefix = self.starts_with(b"r#")
            && self
                .bytes()
                .get(self.index + 2)
                .is_some_and(|next| is_ident_start(*next));
        if raw_prefix {
            self.index += 2;
        }
        let start = self.index;
        let tail = self.bytes().get(start..).unwrap_or_default();
        let length = tail
            .iter()
            .position(|candidate| !is_ident_continue(*candidate))
            .unwrap_or(tail.len());
        let ident = self.bytes().get(start..start + length).unwrap_or_default();
        tokens.push(Token::Ident(String::from_utf8_lossy(ident).into_owned()));
        self.index = start + length;
    }
}

/// Returns the punctuation token for `byte`, when it is punctuation.
const fn punctuation(byte: u8) -> Option<Token> {
    match byte {
        b'{' => Some(Token::OpenBrace),
        b'}' => Some(Token::CloseBrace),
        b',' => Some(Token::Comma),
        b';' => Some(Token::Semi),
        b'*' => Some(Token::Star),
        _ => None,
    }
}

/// Returns whether `byte` can start an identifier.
const fn is_ident_start(byte: u8) -> bool { byte.is_ascii_alphabetic() || byte == b'_' }

/// Returns whether `byte` can continue an identifier.
const fn is_ident_continue(byte: u8) -> bool { byte.is_ascii_alphanumeric() || byte == b'_' }

/// Splits source into the tokens that can form an import path, dropping
/// comments, strings, character literals and unrelated punctuation.
pub(super) fn tokenize(source: &str) -> Vec<Token> {
    let mut cursor = Cursor::new(source);
    let mut tokens = Vec::new();
    while !cursor.is_done() {
        if cursor.starts_with(b"//") {
            cursor.skip_line_comment();
        } else if cursor.starts_with(b"/*") {
            cursor.skip_block_comment();
        } else if cursor.skip_raw_string_if_present() {
            // Consumed as one raw string literal.
        } else if cursor.byte() == Some(b'"') {
            cursor.skip_quoted_string();
        } else if cursor.skip_char_if_present() {
            // Consumed as one character literal.
        } else if cursor.starts_with(b"::") {
            tokens.push(Token::PathSep);
            cursor.advance(2);
        } else {
            cursor.tokenize_one(&mut tokens);
        }
    }
    tokens
}
