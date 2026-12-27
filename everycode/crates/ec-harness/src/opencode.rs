//! OpenCode is an ACP agent (`opencode acp`); this is what it adds to the
//! protocol. Checked against opencode 2.5.1.

use crate::HarnessId;
use crate::acp::AcpAdapter;

/// Adds a message to the running turn; answers `injected` or `promptRequired`.
/// Agents that take it say so with `_meta.steering.supported`.
pub(crate) const STEER: &str = "_session/steering";
/// Where a `session_info_update` reports a compaction.
pub(crate) const COMPACTION: &str = "opencode/compaction";

pub enum OpenCodeAdapter {}

impl OpenCodeAdapter {
    #[expect(
        clippy::new_ret_no_self,
        reason = "OpenCode is the ACP adapter, set up"
    )]
    pub fn new(binary: Option<&str>) -> AcpAdapter {
        AcpAdapter::new(HarnessId::OpenCode, binary.unwrap_or("opencode"), &["acp"])
    }
}
