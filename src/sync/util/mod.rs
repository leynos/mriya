//! Tilde expansion and remote-shell encoding helpers shared by the sync and
//! cloud-init boundaries.

mod expand;
mod rsh;

pub use expand::{
    HomeUnavailable,
    expand_tilde,
    expand_tilde_with_env,
    expand_tilde_with_home,
    home_from_env,
};
pub(super) use rsh::encode_remote_shell;
#[cfg(test)]
pub(super) use rsh::{DecodeError, decode_remote_shell};
