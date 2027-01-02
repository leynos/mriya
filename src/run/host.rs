//! The host facts a run records, re-exported from the sync adapter.
//!
//! The probe command and its guest-format parsing are adapter knowledge, so
//! they live behind [`crate::sync`]. The run layer needs only the typed facts
//! it records in the manifest, which keeps provider and guest details out of
//! the orchestration module.

pub use crate::sync::{
    HOST_PROBE_COMMAND,
    HostProbe,
    HostProbeError,
    parse_host_probe,
    probe_host,
    probe_host_with_env,
};
