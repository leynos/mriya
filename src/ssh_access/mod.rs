//! SSH access preparation for projects without registered keys.
//!
//! This module owns the three access routes Mriya understands, the ephemeral
//! key guard, the key-installation script, and the composition of that script
//! with operator-supplied cloud-init user-data:
//!
//! - [`SshAccessMode`] selects the route (`project-key`, `ephemeral` or `external`).
//! - [`EphemeralKey`] generates, protects, and removes a per-invocation key.
//! - [`render_install_script`] renders the verified shell route that installs the public key for
//!   `root` and the configured SSH user.
//! - [`compose_user_data`] wraps the script with an operator payload in a `multipart/mixed`
//!   document when one is configured.
//! - [`prepare`] ties the pieces together and returns a [`PreparedAccess`].
//! - [`SshAccessRefusal`] is the pre-allocation gate's refusal vocabulary.
//!
//! # Examples
//!
//! ```
//! use mriya::ssh_access::{KeyAccounts, render_install_script};
//!
//! let script = render_install_script(
//!     "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample mriya-ephemeral-1234",
//!     &KeyAccounts::for_user("root"),
//! );
//! assert!(script.starts_with("#!/bin/sh\nset -eu\n"));
//! ```

mod directory;
mod error;
mod gate;
mod identity;
mod key;
mod mode;
mod multipart;
mod prepare;
mod request;
mod restrict;
mod script;
mod user_data;

pub use error::{
    SshAccessCause,
    SshAccessError,
    SshAccessRefusal,
    UserDataCompositionCause,
    classify_project_key_status,
};
pub use gate::check_project_keys;
pub use identity::check_identity_file;
pub use key::EphemeralKey;
pub use mode::SshAccessMode;
pub use prepare::{PreparedAccess, prepare, prepare_with};
pub use request::{
    AccessContext,
    prepare_access,
    prepare_access_with,
    prepare_gated_init_request,
    prepare_gated_init_request_with,
    prepare_gated_run_request,
    prepare_gated_run_request_with,
    prepare_init_request,
    prepare_init_request_with,
    prepare_run_request,
    prepare_run_request_with,
};
pub use script::{KeyAccounts, render_install_script};
pub use user_data::compose_user_data;
