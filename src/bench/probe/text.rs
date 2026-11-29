//! The text and name values a guest-probe parser takes.
//!
//! A probe's output and the name identifying the probe are different domains,
//! and neither is interchangeable with a workload identifier or a command. The
//! newtypes keep those distinctions at the parser boundary, where a caller can
//! otherwise pass the wrong string without a type error.

/// The text one guest probe printed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeText<'a>(pub(crate) &'a str);

impl<'a> From<&'a str> for ProbeText<'a> {
    fn from(text: &'a str) -> Self { Self(text) }
}

impl<'a> From<&'a String> for ProbeText<'a> {
    fn from(text: &'a String) -> Self { Self(text.as_str()) }
}

impl<'a> ProbeText<'a> {
    /// Wraps `text` as a probe's output.
    #[must_use]
    pub const fn new(text: &'a str) -> Self { Self(text) }

    /// Returns the wrapped text.
    #[must_use]
    pub const fn as_str(self) -> &'a str { self.0 }
}

/// The name of the probe that produced some output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeName(pub(crate) &'static str);

impl ProbeName {
    /// Names probe `name`.
    #[must_use]
    pub const fn new(name: &'static str) -> Self { Self(name) }

    /// Returns the probe's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str { self.0 }
}
