//! Rendering of configuration load errors for loaders that parse no CLI flags.
//!
//! `ortho_config` derives a command-line parser for every configuration
//! struct, and its `MissingRequiredValues` report advertises the generated
//! flags. The binary intentionally uses the handwritten `run`/`init` parser
//! and calls the `load_without_cli_args` loaders, so a report that names
//! `--secret-key` would send the user to an argument the binary rejects. This
//! module removes only the command-line routes, leaving the environment and
//! configuration-file routes that the binary does accept.

use ortho_config::{MissingRequiredValue, MissingRequiredValues, OrthoError, SupplyRoute};

/// Renders `error`, omitting command-line routes from a missing-value report.
///
/// Every other error and every environment or configuration-file route
/// renders unchanged. For example, a report that offers `--secret-key`,
/// `SCW_SECRET_KEY=<value>`, and `secret_key = "<value>"` keeps the last two
/// and drops the flag.
#[must_use]
pub(crate) fn render_without_cli_routes(error: &OrthoError) -> String {
    let OrthoError::MissingRequiredValues(report) = error else {
        return error.to_string();
    };
    let (program, items) = report.as_ref().clone().into_parts();
    let filtered = items
        .iter()
        .map(without_command_line_routes)
        .collect::<Vec<_>>();
    MissingRequiredValues::try_new(program, filtered)
        .map_or_else(|| error.to_string(), |trimmed| trimmed.to_string())
}

/// Removes the command-line routes from one missing requirement.
fn without_command_line_routes(item: &MissingRequiredValue) -> MissingRequiredValue {
    let routes = item
        .routes()
        .iter()
        .filter(|route| !matches!(route, SupplyRoute::CommandLine { .. }))
        .cloned()
        .collect();
    MissingRequiredValue::new(item.path().clone(), routes, item.expects_object())
}

#[cfg(test)]
mod tests {
    //! Tests for command-line route filtering in missing-value reports.

    use ortho_config::ConfigPath;

    use super::*;

    fn mixed_error() -> OrthoError {
        let item = MissingRequiredValue::new(
            ConfigPath::new(["secret_key"]),
            vec![
                SupplyRoute::CommandLine {
                    flag: String::from("--secret-key"),
                    takes_value: true,
                },
                SupplyRoute::Environment {
                    variable: String::from("SCW_SECRET_KEY"),
                },
                SupplyRoute::ConfigurationFile {
                    path: ConfigPath::new(["secret_key"]),
                    expects_object: false,
                },
            ],
            false,
        );
        let report = MissingRequiredValues::try_new(Some(String::from("mriya")), [item])
            .expect("one missing value constructs a report");
        OrthoError::MissingRequiredValues(Box::new(report))
    }

    #[test]
    fn command_line_routes_are_removed() {
        let rendered = render_without_cli_routes(&mixed_error());
        assert!(!rendered.contains("--secret-key"), "{rendered}");
        assert!(!rendered.contains("Command-Line Argument"), "{rendered}");
        assert!(rendered.contains("SCW_SECRET_KEY=<value>"), "{rendered}");
        assert!(rendered.contains("secret_key = \"<value>\""), "{rendered}");
    }

    #[test]
    fn other_errors_render_unchanged() {
        let error = OrthoError::Validation {
            key: String::from("secret_key"),
            message: String::from("must not be blank"),
        };
        assert_eq!(render_without_cli_routes(&error), error.to_string());
    }
}
