//! Which terminal a new seat nests under in Herdr's Agents list.
//!
//! A local seat nests under its team's live local supervisor, so the app shows the
//! team as one tree. `orcherd spawn` always passes `outlive_parent` and `no_notify`
//! with it: a seat outlives its supervisor's program (recycles, crashes, exits), and
//! herdr-core never types notes into the supervisor, which only ever receives the
//! daemon's doorbell.

use orcherd_core::{Address, Seat, SeatRole};
use orcherd_hc::wire::{Terminal, TerminalState};

/// The supervisor terminal the seat named `spawning` should nest under, if any.
///
/// None when nesting is turned off, the seat is placed on another machine, it is the
/// supervisor itself, or the team has no supervisor with a live terminal on this machine.
pub fn choose<'a>(
    seats: &'a [Seat],
    spawning: &str,
    role: Option<SeatRole>,
    machine: Option<&str>,
    live: &[Terminal],
    enabled: bool,
) -> Option<&'a str> {
    if !enabled || machine.is_some() || role == Some(SeatRole::Supervisor) {
        return None;
    }
    seats
        .iter()
        .filter(|s| s.role == SeatRole::Supervisor && s.name != spawning)
        .find_map(|s| match &s.address {
            Address::Core {
                machine: None,
                terminal,
            } if live
                .iter()
                .any(|t| &t.address == terminal && t.state == TerminalState::Live) =>
            {
                Some(terminal.as_str())
            }
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat(name: &str, role: SeatRole, address: Address) -> Seat {
        Seat {
            team_id: "team".to_owned(),
            seat_id: format!("seat-{name}"),
            name: name.to_owned(),
            role,
            agent: "claude".to_owned(),
            model: None,
            account: None,
            effort: None,
            address,
            worktree_path: None,
            branch: None,
            keep_open: false,
            resume_session: None,
            standing_brief: None,
            paused_at: None,
            last_seen_at: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn local(terminal: &str) -> Address {
        Address::Core {
            machine: None,
            terminal: terminal.to_owned(),
        }
    }

    fn term(address: &str, state: TerminalState) -> Terminal {
        let mut t: Terminal =
            serde_json::from_value(serde_json::json!({"address": address, "state": "live"}))
                .unwrap();
        t.state = state;
        t
    }

    fn team() -> Vec<Seat> {
        vec![
            seat("boss", SeatRole::Supervisor, local("t1")),
            seat("w1", SeatRole::Worker, local("t2")),
        ]
    }

    #[test]
    fn local_worker_nests_under_live_supervisor() {
        let live = [term("t1", TerminalState::Live)];
        assert_eq!(choose(&team(), "w2", None, None, &live, true), Some("t1"));
        assert_eq!(
            choose(&team(), "w2", Some(SeatRole::Reviewer), None, &live, true),
            Some("t1")
        );
    }

    #[test]
    fn no_parent_when_disabled_remote_or_supervisor() {
        let live = [term("t1", TerminalState::Live)];
        assert_eq!(choose(&team(), "w2", None, None, &live, false), None);
        assert_eq!(choose(&team(), "w2", None, Some("yeti"), &live, true), None);
        assert_eq!(
            choose(&team(), "s2", Some(SeatRole::Supervisor), None, &live, true),
            None
        );
        // Respawning the supervisor seat itself.
        assert_eq!(choose(&team(), "boss", None, None, &live, true), None);
    }

    #[test]
    fn no_parent_when_supervisor_dead_unbound_or_remote() {
        let finished = [term("t1", TerminalState::Finished)];
        assert_eq!(choose(&team(), "w2", None, None, &finished, true), None);
        assert_eq!(choose(&team(), "w2", None, None, &[], true), None);

        let unbound = vec![seat("boss", SeatRole::Supervisor, Address::None)];
        let live = [term("t1", TerminalState::Live)];
        assert_eq!(choose(&unbound, "w2", None, None, &live, true), None);

        let remote = vec![seat(
            "boss",
            SeatRole::Supervisor,
            Address::Core {
                machine: Some("yeti".to_owned()),
                terminal: "t1".to_owned(),
            },
        )];
        assert_eq!(choose(&remote, "w2", None, None, &live, true), None);
    }
}
