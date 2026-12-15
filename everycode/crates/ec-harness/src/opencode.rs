//! OpenCode adapter: a thin named wrapper over the generic ACP client
//! (`opencode acp`), following the same pattern as Skink's `known_agents`
//! list (MIT/Apache-2.0). Antigravity (`agy acp`) is the identical shape and
//! is constructed directly in `adapter_for`.

use crate::acp::AcpAdapter;
use crate::{
    Approval, Capabilities, Effort, HarnessAdapter, HarnessError, HarnessEvent, HarnessId,
    SessionConfig, SessionHandle, SessionId,
};

/// OpenCode via ACP stdio.
pub struct OpenCodeAdapter {
    inner: AcpAdapter,
}

impl OpenCodeAdapter {
    pub fn new(binary: Option<&str>) -> Self {
        Self {
            inner: AcpAdapter::new(HarnessId::OpenCode, binary.unwrap_or("opencode"), &["acp"]),
        }
    }

    pub fn models(&self) -> Vec<String> {
        self.inner.models()
    }

    pub fn modes(&self) -> Vec<String> {
        self.inner.modes()
    }
}

impl HarnessAdapter for OpenCodeAdapter {
    fn kind(&self) -> HarnessId {
        self.inner.kind()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn start_session(&mut self, cfg: SessionConfig) -> Result<SessionHandle, HarnessError> {
        self.inner.start_session(cfg)
    }

    fn send_prompt(&mut self, id: &SessionId, text: &str) -> Result<(), HarnessError> {
        self.inner.send_prompt(id, text)
    }

    fn set_model(&mut self, id: &SessionId, model: &str) -> Result<(), HarnessError> {
        self.inner.set_model(id, model)
    }

    fn set_effort(&mut self, id: &SessionId, effort: Option<Effort>) -> Result<(), HarnessError> {
        self.inner.set_effort(id, effort)
    }

    fn set_mode(&mut self, id: &SessionId, mode: Option<&str>) -> Result<(), HarnessError> {
        self.inner.set_mode(id, mode)
    }

    fn respond_approval(
        &mut self,
        id: &SessionId,
        req_id: &str,
        decision: Approval,
    ) -> Result<(), HarnessError> {
        self.inner.respond_approval(id, req_id, decision)
    }

    fn interrupt(&mut self, id: &SessionId) -> Result<(), HarnessError> {
        self.inner.interrupt(id)
    }

    fn poll_events(&mut self) -> Vec<HarnessEvent> {
        self.inner.poll_events()
    }

    fn stop(&mut self, id: &SessionId) -> Result<(), HarnessError> {
        self.inner.stop(id)
    }
}
