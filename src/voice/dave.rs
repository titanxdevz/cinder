//! Discord DAVE (Audio & Video End-to-End Encryption) protocol state machine & config boundary.
//!
//! # Honest Implementation Boundary
//! Full Discord DAVE E2EE requires:
//! 1. An MLS (Messaging Layer Security, RFC 9420) group implementation to process
//!    external sender packages (op 25), key packages (op 26), proposals (op 27),
//!    commits (op 29), and welcomes (op 30).
//! 2. Per-sender SFrame / AES-128-GCM media-frame encryption derived from the MLS
//!    epoch exporter secret.
//!
//! Because this repository intentionally stays dependency-lean without an MLS C/Rust
//! stack, this module models the protocol version negotiation, transition IDs, epoch
//! lifecycle, and close-code handling (`4017`), and **never** claims E2EE readiness
//! unless an external MLS provider explicitly confirms an active epoch via
//! [`DaveSession::confirm_mls_epoch`].

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// Discord Voice Gateway close code sent when DAVE E2EE is required by the session.
pub const DAVE_CLOSE_CODE_REQUIRED: u16 = 4017;
/// Protocol version indicating DAVE is disabled (transport encryption only).
pub const DAVE_PROTOCOL_VERSION_DISABLED: u16 = 0;
/// Current Discord DAVE protocol version.
pub const DAVE_PROTOCOL_VERSION_V1: u16 = 1;

/// Configuration for the DAVE protocol boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaveConfig {
    /// Whether this client advertises DAVE capability (`max_dave_protocol_version`).
    pub enabled: bool,
    /// Highest DAVE protocol version supported by the configured MLS provider.
    pub max_protocol_version: u16,
}

impl Default for DaveConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_protocol_version: DAVE_PROTOCOL_VERSION_DISABLED,
        }
    }
}

impl DaveConfig {
    /// Returns the `max_dave_protocol_version` value to advertise in Voice Identify (op 0).
    pub fn advertised_version(&self) -> u16 {
        if self.enabled {
            self.max_protocol_version
        } else {
            DAVE_PROTOCOL_VERSION_DISABLED
        }
    }
}

/// Current state of a DAVE E2EE session lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DaveEpochState {
    /// DAVE is disabled; only transport encryption (`aead_xchacha20_poly1305_rtpsize`) is active.
    Disabled,
    /// Waiting for Voice Session Description (op 4) to negotiate `dave_protocol_version`.
    AwaitingProtocolVersion,
    /// A protocol transition has been announced (op 21) and awaits execution (op 22).
    AwaitingTransition {
        transition_id: u16,
        target_version: u16,
    },
    /// Waiting for an external MLS provider to complete handshake/commit and supply epoch keys.
    MlsPending { epoch: u64, protocol_version: u16 },
    /// An external MLS provider confirmed epoch keys are installed and active.
    Ready { epoch: u64, protocol_version: u16 },
    /// Session was downgraded or rejected (for example, close code `4017` without MLS support).
    Downgraded { reason: String },
}

/// Structured state machine tracking Discord DAVE E2EE negotiation and transitions.
#[derive(Debug, Clone)]
pub struct DaveSession {
    config: DaveConfig,
    protocol_version: u16,
    current_epoch: u64,
    pending_transition_id: Option<u16>,
    ready_transitions: Vec<u16>,
    state: DaveEpochState,
}

impl DaveSession {
    pub fn new(config: DaveConfig) -> Self {
        let initial_state = if config.enabled && config.max_protocol_version > 0 {
            DaveEpochState::AwaitingProtocolVersion
        } else {
            DaveEpochState::Disabled
        };

        Self {
            config,
            protocol_version: DAVE_PROTOCOL_VERSION_DISABLED,
            current_epoch: 0,
            pending_transition_id: None,
            ready_transitions: Vec::new(),
            state: initial_state,
        }
    }

    pub fn config(&self) -> &DaveConfig {
        &self.config
    }

    pub fn state(&self) -> &DaveEpochState {
        &self.state
    }

    pub fn protocol_version(&self) -> u16 {
        self.protocol_version
    }

    pub fn current_epoch(&self) -> u64 {
        self.current_epoch
    }

    pub fn pending_transition_id(&self) -> Option<u16> {
        self.pending_transition_id
    }

    /// Returns `true` ONLY when an external MLS provider has confirmed keys for the active epoch.
    pub fn is_e2ee_ready(&self) -> bool {
        matches!(self.state, DaveEpochState::Ready { .. })
    }

    /// Returns `true` when Discord requested DAVE > 0 and an external MLS provider must supply keys.
    pub fn requires_mls_provider(&self) -> bool {
        self.protocol_version > DAVE_PROTOCOL_VERSION_DISABLED && !self.is_e2ee_ready()
    }

    /// Handles `dave_protocol_version` received in Voice Session Description (op 4).
    pub fn on_session_description(&mut self, dave_protocol_version: u16) {
        self.protocol_version = dave_protocol_version;
        if dave_protocol_version == DAVE_PROTOCOL_VERSION_DISABLED {
            self.state = DaveEpochState::Disabled;
            self.pending_transition_id = None;
            self.ready_transitions.clear();
            info!("DAVE disabled for voice session (transport encryption only)");
        } else {
            self.state = DaveEpochState::MlsPending {
                epoch: self.current_epoch,
                protocol_version: dave_protocol_version,
            };
            warn!(
                dave_protocol_version,
                "DAVE protocol negotiated; awaiting external MLS provider to install epoch keys"
            );
        }
    }

    /// Records a DAVE Prepare Transition event (Voice Gateway op 21).
    pub fn prepare_transition(&mut self, transition_id: u16, target_version: u16) {
        self.pending_transition_id = Some(transition_id);
        if !self.ready_transitions.contains(&transition_id) {
            self.ready_transitions.push(transition_id);
        }
        self.state = DaveEpochState::AwaitingTransition {
            transition_id,
            target_version,
        };
    }

    /// Records a DAVE Prepare Epoch event (Voice Gateway op 24).
    pub fn prepare_epoch(&mut self, epoch: u64, protocol_version: u16) {
        self.current_epoch = epoch;
        self.protocol_version = protocol_version;
        if protocol_version == DAVE_PROTOCOL_VERSION_DISABLED {
            self.state = DaveEpochState::Disabled;
            self.ready_transitions.clear();
        } else {
            self.state = DaveEpochState::MlsPending {
                epoch,
                protocol_version,
            };
        }
    }

    /// Executes a previously prepared transition (Voice Gateway op 22).
    ///
    /// Validates that `transition_id` is registered in `ready_transitions`, removes the
    /// consumed entry (and any earlier stale pending state), and returns `true` on success.
    /// Unknown or already-consumed transition IDs are rejected with `false` without
    /// mutating session state.
    pub fn execute_transition(&mut self, transition_id: u16) -> bool {
        let Some(pos) = self
            .ready_transitions
            .iter()
            .position(|&id| id == transition_id)
        else {
            warn!(
                transition_id,
                "ignoring execute_transition for unknown or already-consumed transition ID"
            );
            return false;
        };

        // Drain the executed entry and any earlier entries up to it so ready_transitions stays bounded.
        self.ready_transitions.drain(0..=pos);

        let target_version = match self.state {
            DaveEpochState::AwaitingTransition {
                transition_id: pending_id,
                target_version,
            } if pending_id == transition_id => target_version,
            _ => self.protocol_version,
        };

        if self.pending_transition_id == Some(transition_id) {
            self.pending_transition_id = None;
        }
        self.protocol_version = target_version;

        if target_version == DAVE_PROTOCOL_VERSION_DISABLED {
            self.state = DaveEpochState::Disabled;
        } else {
            self.state = DaveEpochState::MlsPending {
                epoch: self.current_epoch,
                protocol_version: target_version,
            };
        }
        true
    }

    /// Explicit integration hook for an external MLS provider to confirm that epoch keys
    /// have been installed and media-frame SFrame encryption is genuinely active.
    pub fn confirm_mls_epoch(&mut self, epoch: u64) {
        if self.protocol_version == DAVE_PROTOCOL_VERSION_DISABLED {
            return;
        }
        self.current_epoch = epoch;
        self.state = DaveEpochState::Ready {
            epoch,
            protocol_version: self.protocol_version,
        };
    }

    /// Handles a Voice Gateway WebSocket close code.
    /// Returns `true` if the close code indicates DAVE E2EE is mandatory (`4017`).
    pub fn handle_close_code(&mut self, code: u16) -> bool {
        if code == DAVE_CLOSE_CODE_REQUIRED {
            self.state = DaveEpochState::Downgraded {
                reason: "Voice Gateway closed with 4017: DAVE E2EE required by Discord".to_string(),
            };
            warn!(code, "voice session rejected because DAVE E2EE is required");
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_config_advertises_zero() {
        let cfg = DaveConfig::default();
        assert_eq!(cfg.advertised_version(), 0);
        let session = DaveSession::new(cfg);
        assert_eq!(session.state(), &DaveEpochState::Disabled);
        assert!(!session.is_e2ee_ready());
        assert!(!session.requires_mls_provider());
    }

    #[test]
    fn negotiation_stays_pending_until_mls_confirms() {
        let cfg = DaveConfig {
            enabled: true,
            max_protocol_version: DAVE_PROTOCOL_VERSION_V1,
        };
        let mut session = DaveSession::new(cfg);
        assert_eq!(session.state(), &DaveEpochState::AwaitingProtocolVersion);

        session.on_session_description(DAVE_PROTOCOL_VERSION_V1);
        assert!(!session.is_e2ee_ready());
        assert!(session.requires_mls_provider());
        assert!(matches!(
            session.state(),
            DaveEpochState::MlsPending {
                epoch: 0,
                protocol_version: 1
            }
        ));

        session.confirm_mls_epoch(1);
        assert!(session.is_e2ee_ready());
        assert!(!session.requires_mls_provider());
        assert_eq!(
            session.state(),
            &DaveEpochState::Ready {
                epoch: 1,
                protocol_version: 1
            }
        );
    }

    #[test]
    fn transition_lifecycle_works() {
        let mut session = DaveSession::new(DaveConfig {
            enabled: true,
            max_protocol_version: DAVE_PROTOCOL_VERSION_V1,
        });
        session.prepare_transition(7, DAVE_PROTOCOL_VERSION_V1);
        assert_eq!(session.pending_transition_id(), Some(7));
        assert!(!session.is_e2ee_ready());

        // Unknown/mismatched transition ID is rejected without mutating state.
        assert!(!session.execute_transition(99));
        assert_eq!(session.pending_transition_id(), Some(7));

        assert!(session.execute_transition(7));
        assert_eq!(session.pending_transition_id(), None);
        assert!(session.ready_transitions.is_empty());
        assert!(matches!(
            session.state(),
            DaveEpochState::MlsPending {
                protocol_version: 1,
                ..
            }
        ));

        // Re-executing an already-consumed transition ID is rejected.
        assert!(!session.execute_transition(7));

        session.prepare_transition(8, DAVE_PROTOCOL_VERSION_DISABLED);
        assert!(session.execute_transition(8));
        assert!(session.ready_transitions.is_empty());
        assert_eq!(session.state(), &DaveEpochState::Disabled);
    }

    #[test]
    fn close_code_4017_marks_downgraded() {
        let mut session = DaveSession::new(DaveConfig::default());
        assert!(!session.handle_close_code(1000));
        assert!(session.handle_close_code(DAVE_CLOSE_CODE_REQUIRED));
        assert!(matches!(session.state(), DaveEpochState::Downgraded { .. }));
    }
}
