//! In-memory configuration writer for init scenarios.

use std::sync::{Arc, Mutex};

use camino::Utf8PathBuf;
use mriya::{ConfigWriter, ExpectedPrevious, VolumeConfigError, VolumeConfigOutcome};

/// In-memory config store for behavioural tests.
#[derive(Clone, Debug)]
pub struct MemoryConfigStore {
    state: Arc<Mutex<ConfigState>>,
}

#[derive(Debug, Default)]
struct ConfigState {
    existing_volume_id: Option<String>,
    write_calls: u32,
    fail_not_durable: bool,
    symlinked_target: bool,
}

impl MemoryConfigStore {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ConfigState::default())),
        }
    }

    pub fn with_existing(volume_id: &str) -> Self {
        let store = Self::new();
        store
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .existing_volume_id = Some(volume_id.to_owned());
        store
    }

    /// Makes the next write report a published-but-unflushed file.
    pub fn fail_not_durable(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fail_not_durable = true;
    }

    /// Makes the store report a symlinked write target during preflight.
    pub fn with_symlinked_target(self) -> Self {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .symlinked_target = true;
        self
    }

    pub fn write_calls(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .write_calls
    }

    fn lock_state(
        &self,
        context: &str,
    ) -> Result<std::sync::MutexGuard<'_, ConfigState>, VolumeConfigError> {
        self.state.lock().map_err(|err| VolumeConfigError::Access {
            path: Utf8PathBuf::from("in-memory"),
            message: format!("lock poisoned in {context}: {err}"),
        })
    }
}

impl ConfigWriter for MemoryConfigStore {
    fn current_volume_id(&self) -> Result<Option<String>, VolumeConfigError> {
        Ok(self
            .lock_state("current_volume_id")?
            .existing_volume_id
            .clone())
    }

    fn preflight_write(&self) -> Result<(), VolumeConfigError> {
        let state = self.lock_state("preflight_write")?;
        if state.symlinked_target {
            return Err(VolumeConfigError::Symlinked {
                path: Utf8PathBuf::from("mriya.toml"),
            });
        }
        Ok(())
    }

    fn write_volume_id(
        &self,
        volume_id: &str,
        force: bool,
        expected_previous: ExpectedPrevious<'_>,
    ) -> Result<VolumeConfigOutcome, VolumeConfigError> {
        let mut state = self.lock_state("write_volume_id")?;
        if !expected_previous.is_satisfied_by(state.existing_volume_id.as_deref()) {
            return Err(VolumeConfigError::ChangedSinceCheck {
                path: Utf8PathBuf::from("mriya.toml"),
                expected: expected_previous.expected_id(),
                actual: state.existing_volume_id.clone(),
            });
        }
        if let Some(existing) = state.existing_volume_id.as_ref()
            && !force
        {
            return Err(VolumeConfigError::AlreadyConfigured {
                volume_id: existing.clone(),
            });
        }
        state.write_calls += 1;
        if std::mem::take(&mut state.fail_not_durable) {
            // The file may already name the new volume, so the caller must not
            // roll back the volume it just created. The flag is one-shot and
            // consumed only by this accepted write.
            state.existing_volume_id = Some(volume_id.to_owned());
            return Ok(VolumeConfigOutcome::Unconfirmed(Utf8PathBuf::from(
                "mriya.toml",
            )));
        }
        state.existing_volume_id = Some(volume_id.to_owned());
        Ok(VolumeConfigOutcome::Published(Utf8PathBuf::from(
            "mriya.toml",
        )))
    }
}
