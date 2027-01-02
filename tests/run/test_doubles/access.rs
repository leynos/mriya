//! Project SSH key status scripting and accounting for the run backend double.
//!
//! The methods live beside the double rather than in the orchestrator tests so
//! every access scenario reads the same recorded evidence.

use mriya::ProjectKeyStatus;

use super::ScriptedBackend;

impl ScriptedBackend {
    /// Scripts the result `project_ssh_key_status` returns.
    ///
    /// The default is [`ProjectKeyStatus::Present`] with one key, so existing
    /// scenarios pass the `project-key` gate unchanged.
    pub fn with_project_key_status(&self, status: ProjectKeyStatus) -> &Self {
        self.lock().status = Some(status);
        self
    }

    /// Returns the project identifier the last `project_ssh_key_status` call
    /// received, if any.
    pub fn status_project(&self) -> Option<String> { self.lock().status_project.clone() }

    /// Returns how many times `project_ssh_key_status` was called.
    pub fn status_calls(&self) -> u32 { self.lock().status_calls }

    /// Returns how many instances were created.
    pub fn instance_creates(&self) -> u32 { self.lock().instance_creates }

    /// Returns the request the last instance create received.
    pub fn created_request(&self) -> Option<mriya::InstanceRequest> {
        self.lock().created_request.clone()
    }
}
