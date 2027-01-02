//! Token and environment expansion for system SSH `Include` arguments.
//!
//! OpenSSH expands `${NAME}` environment references and `%` tokens before it
//! resolves an `Include` path. The rewriter uses the same environment to
//! resolve concrete paths when possible, and turns the remaining token
//! spellings into wildcard components so matching system files can be copied
//! and rewritten for runtime token expansion.

use mockable::Env;

/// Result of expanding environment references in one include argument.
pub(super) struct EnvironmentExpansion {
    /// The argument after substituting available environment variables.
    pub(super) text: String,
    /// Whether at least one `${NAME}` reference had no value.
    pub(super) missing_environment: bool,
}

/// Expands each `${NAME}` reference in `argument` through `env`.
///
/// A missing variable leaves its original reference in place and marks the
/// expansion incomplete, matching OpenSSH's runtime failure for that
/// reference while allowing the caller to preserve the original base.
pub(super) fn expand_environment(
    argument: &str,
    env: &(impl Env + ?Sized),
) -> EnvironmentExpansion {
    let characters: Vec<char> = argument.chars().collect();
    let mut text = String::with_capacity(argument.len());
    let mut missing_environment = false;
    let mut index = 0;
    while let Some(&character) = characters.get(index) {
        let Some((name, next)) = environment_reference(&characters, index) else {
            text.push(character);
            index += 1;
            continue;
        };
        if let Some(value) = env.string(&name) {
            text.push_str(&value);
        } else {
            push_unresolved(&mut text, &name);
            missing_environment = true;
        }
        index = next;
    }
    EnvironmentExpansion {
        text,
        missing_environment,
    }
}

/// Returns the variable name and index after a complete `${NAME}` reference
/// starting at `index`, when one is present.
fn environment_reference(characters: &[char], index: usize) -> Option<(String, usize)> {
    if characters.get(index) != Some(&'$') || characters.get(index + 1) != Some(&'{') {
        return None;
    }
    let close = characters
        .iter()
        .skip(index + 2)
        .position(|&candidate| candidate == '}')
        .map(|offset| index + 2 + offset)?;
    let name = characters
        .iter()
        .skip(index + 2)
        .take(close.saturating_sub(index + 2))
        .collect();
    Some((name, close + 1))
}

/// Appends an unresolved reference unchanged to `text`.
fn push_unresolved(text: &mut String, name: &str) {
    text.push_str("${");
    text.push_str(name);
    text.push('}');
}

/// Reports whether `text` still contains a percent token or environment
/// reference that OpenSSH expands at runtime.
pub(super) fn has_runtime_token(text: &str) -> bool { text.contains('%') || text.contains("${") }

/// Replaces runtime tokens and environment references in `argument` with
/// `*` so the same path shape can be matched against filesystem entries.
///
/// `%%` stays a literal percent sign because OpenSSH expands it to one. A
/// malformed reference without a closing brace is left untouched.
pub(super) fn wildcard_for_tokens(argument: &str) -> String {
    let characters: Vec<char> = argument.chars().collect();
    let mut pattern = String::with_capacity(argument.len());
    let mut index = 0;
    while let Some(&character) = characters.get(index) {
        match character {
            '$' if characters.get(index + 1) == Some(&'{') => {
                if let Some(close) = characters
                    .iter()
                    .skip(index + 2)
                    .position(|&candidate| candidate == '}')
                    .map(|offset| index + 2 + offset)
                {
                    pattern.push('*');
                    index = close + 1;
                } else {
                    pattern.push(character);
                    index += 1;
                }
            }
            '%' => match characters.get(index + 1) {
                Some('%') => {
                    pattern.push('%');
                    index += 2;
                }
                Some(next) if next.is_ascii_alphanumeric() => {
                    pattern.push('*');
                    index += 2;
                }
                _ => {
                    pattern.push('%');
                    index += 1;
                }
            },
            _ => {
                pattern.push(character);
                index += 1;
            }
        }
    }
    pattern
}

#[cfg(test)]
mod tests {
    //! Unit tests for include argument token expansion.

    use super::{expand_environment, wildcard_for_tokens};
    use crate::test_helpers::mock_env;

    #[test]
    fn expands_known_environment_references_and_preserves_missing_ones() {
        let env = mock_env(&[("CONFIG_FILE", "/etc/ssh/extra.conf")]);

        let expanded = expand_environment("${CONFIG_FILE}", &env);
        assert_eq!(expanded.text, "/etc/ssh/extra.conf");
        assert!(!expanded.missing_environment);

        let missing = expand_environment("conf.d/${MISSING}.conf", &env);
        assert_eq!(missing.text, "conf.d/${MISSING}.conf");
        assert!(missing.missing_environment);
    }

    #[test]
    fn turns_tokens_and_unresolved_references_into_wildcards() {
        assert_eq!(
            wildcard_for_tokens("ssh_config.d/%h.conf"),
            "ssh_config.d/*.conf"
        );
        assert_eq!(
            wildcard_for_tokens("ssh_config.d/${STEM}.conf"),
            "ssh_config.d/*.conf"
        );
        assert_eq!(
            wildcard_for_tokens("conf.d/100%%%p.conf"),
            "conf.d/100%*.conf"
        );
    }
}
