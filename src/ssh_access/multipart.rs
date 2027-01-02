//! Rendering of the `multipart/mixed` cloud-init user-data document.
//!
//! The key-installation script is the first part and the operator's payload
//! is the second. File names sort in that order so a cloud-init version that
//! orders parts by filename still installs the key first.

use std::fmt::Write as _;

use super::user_data::{KeyScript, UserPayload};

/// MIME media type of the combined document.
const MULTIPART_TYPE: &str = "multipart/mixed";
/// Media type of the key script part.
pub(super) const SHELL_TYPE: &str = "text/x-shellscript";
/// File name of the key script part.
///
/// The name sorts before the user part's name in the `multipart/mixed`
/// documents cloud-init is documented to process, so the key script runs first
/// even if a cloud-init version orders parts by filename.
pub(super) const KEY_PART_FILENAME: &str = "00-mriya-key.sh";
/// File name of the user payload part.
pub(super) const USER_PART_FILENAME: &str = "01-user-data";

/// Accumulates a `multipart/mixed` document with the key part first.
pub(super) struct MultipartDocument {
    /// Boundary token used to delimit parts.
    boundary: String,
    /// Rendered document text.
    text: String,
}

impl MultipartDocument {
    /// Renders the document with the key part before the user part.
    pub(super) fn render(
        boundary: &str,
        key_script: &KeyScript<'_>,
        payload: &UserPayload<'_>,
        user_content_type: &'static str,
    ) -> String {
        let mut document = Self {
            boundary: boundary.to_owned(),
            text: format!(
                "Content-Type: {MULTIPART_TYPE}; boundary={boundary}\nMIME-Version: 1.0\n\n"
            ),
        };
        document.push_part(&PartSpec {
            filename: KEY_PART_FILENAME,
            content_type: SHELL_TYPE,
            body: key_script.as_str(),
        });
        document.push_part(&PartSpec {
            filename: USER_PART_FILENAME,
            content_type: user_content_type,
            body: payload.as_str(),
        });
        writeln!(document.text, "--{}--", document.boundary).ok();
        document.text
    }

    /// Appends one MIME part with its headers and body.
    fn push_part(&mut self, spec: &PartSpec<'_>) {
        write!(
            self.text,
            "--{boundary}\n\
             Content-Type: {content_type}; name=\"{filename}\"\n\
             Content-Transfer-Encoding: 8bit\n\
             Content-Disposition: attachment; filename=\"{filename}\"\n\n",
            boundary = self.boundary,
            content_type = spec.content_type,
            filename = spec.filename,
        )
        .ok();
        self.text.push_str(spec.body);
        if !spec.body.ends_with('\n') {
            self.text.push('\n');
        }
        self.text.push('\n');
    }
}

/// The headers and body one MIME part carries.
pub(super) struct PartSpec<'a> {
    /// File name shown in the part's `Content-Type` and `Content-Disposition`.
    pub(super) filename: &'static str,
    /// Media type of the part's body.
    pub(super) content_type: &'static str,
    /// Text placed verbatim after the part headers.
    pub(super) body: &'a str,
}
