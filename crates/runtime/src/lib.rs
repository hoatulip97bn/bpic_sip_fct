//! Slot/station lifecycle state machine (plan §2, Rev 5 G3). Explicit
//! branches to Hold/Abort/Quarantine; illegal transitions are errors, never
//! collapsed. `FactoryAck → SortAck` requires an explicit sort permission —
//! file delivery, plugin receipts and operator clicks never authorize sort.

use bpic_domain::verdict::SortPermission;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Idle,
    Identify,
    Preflight,
    RouteAllowed,
    Armed,
    Running,
    SafeDown,
    ResultDurable,
    FactoryAck,
    SortAck,
    Closed,
    Hold,
    Abort,
    Quarantine,
}

use State::*;

/// Approved transition table. Anything not listed is rejected.
/// `FactoryAck → SortAck` additionally requires `authorize_sort` (G3).
const TRANSITIONS: &[(State, State)] = &[
    (Idle, Identify),
    (Identify, Preflight),
    (Identify, Hold),
    (Identify, Abort),
    (Preflight, RouteAllowed),
    (Preflight, Hold),
    (RouteAllowed, Armed),
    (RouteAllowed, Hold),
    (Armed, Running),
    (Armed, Abort),
    (Running, SafeDown),
    (Running, Hold),
    (Running, Abort),
    (Running, Quarantine),
    (Hold, SafeDown),
    (Hold, Abort),
    (Abort, SafeDown),
    (Quarantine, SafeDown),
    (SafeDown, ResultDurable),
    (ResultDurable, FactoryAck),
    (FactoryAck, SortAck),
    (SortAck, Closed),
    (ResultDurable, Closed),
];

#[derive(Debug, thiserror::Error)]
pub enum TransitionError {
    #[error("illegal station transition {from:?} -> {to:?}")]
    Illegal { from: State, to: State },
    #[error("SortAck refused: no sort permission authorized (G3: signed policy or validated handler SORT_ACK required; G0 route-approval answer still open)")]
    SortUnauthorized,
    #[error("SortAck refused: permission is explicitly denied")]
    SortDenied,
}

#[derive(Debug)]
pub struct StationStateMachine {
    state: State,
    /// Set by `authorize_sort`; consumed by the SortAck transition.
    sort_permission: Option<SortPermission>,
    history: Vec<(State, State)>,
}

impl Default for StationStateMachine {
    fn default() -> Self {
        Self {
            state: State::Idle,
            sort_permission: None,
            history: Vec::new(),
        }
    }
}

impl StationStateMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn history(&self) -> &[(State, State)] {
        &self.history
    }

    /// Authorize the SortAck transition with an explicit permission object.
    /// Callers: signed station policy (GrantedByPolicy) or station_io after
    /// correlating a validated handler SORT_ACK to this attempt
    /// (GrantedByHandlerAck). Nothing else may call this (G3).
    pub fn authorize_sort(&mut self, permission: SortPermission) {
        self.sort_permission = Some(permission);
    }

    pub fn transition(&mut self, to: State) -> Result<(), TransitionError> {
        // Legality first: a refused transition never mutates state, so the
        // denial reason is deterministic regardless of pending permission.
        if !TRANSITIONS.contains(&(self.state, to)) {
            return Err(TransitionError::Illegal {
                from: self.state,
                to,
            });
        }
        // G3 gate: SortAck additionally requires explicit permission.
        if to == SortAck {
            match self.sort_permission {
                None => return Err(TransitionError::SortUnauthorized),
                Some(SortPermission::Denied) => return Err(TransitionError::SortDenied),
                _ => {
                    self.sort_permission = None; // single-use
                    self.history.push((self.state, to));
                    self.state = to;
                    return Ok(());
                }
            }
        }
        self.history.push((self.state, to));
        self.state = to;
        Ok(())
    }

    /// Full offline happy path used by sim runs and tests. Offline runs may
    /// declare a test permission (they never sort production parts).
    pub fn run_offline_happy_path(&mut self) {
        for s in [
            Identify,
            Preflight,
            RouteAllowed,
            Armed,
            Running,
            SafeDown,
            ResultDurable,
            FactoryAck,
        ] {
            self.transition(s).expect("happy path transition");
        }
        self.authorize_sort(SortPermission::GrantedByPolicy);
        self.transition(SortAck).expect("offline sort permission");
        self.transition(Closed).expect("close");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path() {
        let mut sm = StationStateMachine::new();
        sm.run_offline_happy_path();
        assert_eq!(sm.state(), Closed);
        assert_eq!(sm.history().len(), 10);
    }

    #[test]
    fn rejects_skip_and_backwards() {
        let mut sm = StationStateMachine::new();
        assert!(matches!(
            sm.transition(Armed),
            Err(TransitionError::Illegal { .. })
        ));
        assert!(matches!(
            sm.transition(Running),
            Err(TransitionError::Illegal { .. })
        ));
        sm.transition(Identify).unwrap();
        assert!(matches!(
            sm.transition(Idle),
            Err(TransitionError::Illegal { .. })
        ));
    }

    #[test]
    fn error_branches_distinct() {
        let mut sm = StationStateMachine::new();
        sm.transition(Identify).unwrap();
        sm.transition(Preflight).unwrap();
        sm.transition(Hold).unwrap();
        assert_eq!(sm.state(), Hold);
        sm.transition(SafeDown).unwrap();
        assert_eq!(sm.state(), SafeDown);
    }

    #[test]
    fn g3_sortack_requires_permission() {
        // Drive to FactoryAck.
        let mut sm = StationStateMachine::new();
        for s in [
            Identify,
            Preflight,
            RouteAllowed,
            Armed,
            Running,
            SafeDown,
            ResultDurable,
            FactoryAck,
        ] {
            sm.transition(s).unwrap();
        }
        // No permission: refused, and state unchanged.
        assert!(matches!(
            sm.transition(SortAck),
            Err(TransitionError::SortUnauthorized)
        ));
        assert_eq!(sm.state(), FactoryAck);
        // Denied permission: explicitly refused.
        sm.authorize_sort(SortPermission::Denied);
        assert!(matches!(
            sm.transition(SortAck),
            Err(TransitionError::SortDenied)
        ));
        // Handler-ack permission: allowed, single-use.
        sm.authorize_sort(SortPermission::GrantedByHandlerAck);
        sm.transition(SortAck).unwrap();
        assert!(matches!(
            sm.transition(SortAck),
            Err(TransitionError::Illegal { .. })
        ));
        // Permission does not leak to a second SortAck attempt.
        sm.authorize_sort(SortPermission::GrantedByPolicy);
        assert!(matches!(
            sm.transition(SortAck),
            Err(TransitionError::Illegal { .. })
        ));
    }
}
