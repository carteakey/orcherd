//! Shows spawned seats in the Herdr desktop app (#9) and namespaces `herdr-core`
//! terminal names per team (#80) so concurrent teams on the same host never collide.
//!
//! The app adopts an `hc` terminal only when it carries `herdr.space=<id>`; without
//! `herdr.tab` it opens the terminal as a new tab in that space, and a space id it doesn't
//! know becomes a new space. Giving every seat of a team the same id puts the team in its
//! own space, so Herdr's Agents list, grouped by space, groups agents by team. The orcherd
//! board mod names each such space after its team.

pub const SPACE_LABEL: &str = "herdr.space";

/// Prefix of the space ids orcherd assigns; the board mod renames these spaces.
pub const TEAM_SPACE_PREFIX: &str = "orcherd-";

/// Maximum terminal name length accepted by `herdr-core` (`hc run --name`: 1–32 of `a-z 0-9 - _`).
pub const MAX_TERMINAL_NAME_LEN: usize = 32;

const TEAM_HASH_LEN: usize = 6;
const SEAT_HASH_LEN: usize = 4;
const MAX_TEAM_SLUG_LEN: usize = 8;

/// The `herdr.space` for a new seat of `team_id`, or `None` to leave it headless.
///
/// Space ids are local to a machine and the app only adopts remote terminals in spaces
/// it started there, so seats placed `--on` another machine stay headless.
pub fn team_space(team_id: &str, machine: Option<&str>) -> Option<String> {
    machine
        .is_none()
        .then(|| format!("{TEAM_SPACE_PREFIX}{team_id}"))
}

/// Derives a deterministic, `herdr-core`-valid (`1..=32` chars of `[a-z0-9_-]`)
/// terminal name namespaced to `(team_id, seat_name)` so simultaneous teams on the
/// same host never collide on bare seat names (#80).
///
/// Format:
/// - `<team_slug>-<6hex_team_hash>-<seat_part>` when a readable team slug fits cleanly
///   inside the 32-character limit alongside the seat name.
/// - `<6hex_team_hash>-<seat_part>` when `team_name` has no slug characters or the seat
///   name needs the extra budget.
/// - If `seat_name` is truncated or changed by sanitization, `<seat_part>` ends with a
///   4-hex-char hash of the raw `seat_name` so distinct seats in one team never collide.
pub fn seat_terminal_name(team_id: &str, team_name: &str, seat_name: &str) -> String {
    let team_hash = short_hash(team_id, TEAM_HASH_LEN);
    let team_slug = sanitize_hc_segment(team_name);
    let sanitized_seat = sanitize_hc_segment(seat_name);
    let seat_slug = if sanitized_seat.is_empty() {
        "seat".to_owned()
    } else {
        sanitized_seat
    };
    let seat_changed = seat_slug != seat_name;
    let desired_seat_len = if seat_changed {
        seat_slug.len() + 1 + SEAT_HASH_LEN
    } else {
        seat_slug.len()
    };

    let avail_for_team_slug =
        MAX_TERMINAL_NAME_LEN.saturating_sub(TEAM_HASH_LEN + 2 + desired_seat_len);
    let slug_cap = MAX_TEAM_SLUG_LEN.min(avail_for_team_slug);
    let team_prefix = if !team_slug.is_empty() && (slug_cap >= 3 || slug_cap >= team_slug.len()) {
        let end = slug_cap.min(team_slug.len());
        let cut = team_slug
            .get(..end)
            .unwrap_or("")
            .trim_end_matches(['-', '_']);
        if cut.is_empty() {
            team_hash
        } else {
            format!("{cut}-{team_hash}")
        }
    } else {
        team_hash
    };

    let seat_budget = MAX_TERMINAL_NAME_LEN.saturating_sub(team_prefix.len() + 1);
    let seat_part = if !seat_changed && seat_slug.len() <= seat_budget {
        seat_slug
    } else {
        let seat_hash = short_hash(seat_name, SEAT_HASH_LEN);
        let prefix_cap = seat_budget.saturating_sub(SEAT_HASH_LEN + 1);
        let end = prefix_cap.min(seat_slug.len());
        let cut = seat_slug
            .get(..end)
            .unwrap_or("")
            .trim_end_matches(['-', '_']);
        if cut.is_empty() {
            seat_hash
        } else {
            format!("{cut}-{seat_hash}")
        }
    };

    format!("{team_prefix}-{seat_part}")
}

/// Sanitizes `raw` to `herdr-core`'s `[a-z0-9_-]` alphabet, collapsing runs of `-`
/// and trimming leading/trailing `-` and `_`. Output is guaranteed pure ASCII.
fn sanitize_hc_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if ch == '_' {
            out.push('_');
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches(['-', '_']).to_owned()
}

/// Deterministic 64-bit FNV-1a + SplitMix64 avalanche hash truncated to `hex_chars`
/// lowercase hex digits so even single-character ID differences spread cleanly.
fn short_hash(input: &str, hex_chars: usize) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in input.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    let full = format!("{h:016x}");
    let end = hex_chars.min(full.len());
    full.get(..end).unwrap_or(&full).to_owned()
}

#[cfg(test)]
mod tests {
    use super::{MAX_TERMINAL_NAME_LEN, seat_terminal_name, team_space};

    fn is_valid_hc_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_TERMINAL_NAME_LEN
            && !name.starts_with(['-', '_'])
            && !name.ends_with(['-', '_'])
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    }

    #[test]
    fn local_seats_share_their_team_space_and_remote_seats_stay_headless() {
        assert_eq!(
            team_space("team-c6cbab4f0a2f", None).as_deref(),
            Some("orcherd-team-c6cbab4f0a2f")
        );
        assert_eq!(team_space("team-c6cbab4f0a2f", Some("m1")), None);
    }

    #[test]
    fn terminal_names_are_team_namespaced_deterministic_and_hc_valid() {
        let a = seat_terminal_name("team-aaaaaaaaaaaa", "proj-a", "worker-muse-1");
        let b = seat_terminal_name("team-bbbbbbbbbbbb", "proj-b", "worker-muse-1");
        assert_ne!(a, b);
        assert_eq!(
            a,
            seat_terminal_name("team-aaaaaaaaaaaa", "proj-a", "worker-muse-1")
        );
        assert!(is_valid_hc_name(&a), "invalid hc name: {a}");
        assert!(is_valid_hc_name(&b), "invalid hc name: {b}");
        assert!(
            a.starts_with("proj-a-") && a.ends_with("-worker-muse-1"),
            "{a}"
        );
        assert!(
            b.starts_with("proj-b-") && b.ends_with("-worker-muse-1"),
            "{b}"
        );

        // Identical team names with distinct team_ids (e.g. separate stores or recreated team)
        // and long team names sharing a prefix must still produce distinct hc names.
        let same_name_1 = seat_terminal_name(
            "team-111111111111",
            "night-shift-2026-12-15-1",
            "worker-muse-1",
        );
        let same_name_2 = seat_terminal_name(
            "team-222222222222",
            "night-shift-2026-12-15-2",
            "worker-muse-1",
        );
        assert_ne!(same_name_1, same_name_2);
        assert!(is_valid_hc_name(&same_name_1), "{same_name_1}");
        assert!(is_valid_hc_name(&same_name_2), "{same_name_2}");

        // Long seat names exceeding 32 chars remain bounded and collision-free.
        let long_1 = seat_terminal_name(
            "team-111111111111",
            "alpha",
            "very-long-seat-name-that-exceeds-limit-1",
        );
        let long_2 = seat_terminal_name(
            "team-111111111111",
            "alpha",
            "very-long-seat-name-that-exceeds-limit-2",
        );
        assert_ne!(long_1, long_2);
        assert!(is_valid_hc_name(&long_1), "{long_1}");
        assert!(is_valid_hc_name(&long_2), "{long_2}");

        // Mixed-case or punctuation-bearing seat names sanitize without collapsing together.
        let slash = seat_terminal_name("team-111111111111", "My Team!", "Worker/1");
        let dot = seat_terminal_name("team-111111111111", "My Team!", "Worker.1");
        assert_ne!(slash, dot);
        assert!(is_valid_hc_name(&slash), "{slash}");
        assert!(is_valid_hc_name(&dot), "{dot}");

        // Degenerate empty/punctuation inputs still produce valid hc names.
        let weird = seat_terminal_name("", "!!!", "---");
        assert!(is_valid_hc_name(&weird), "{weird}");
    }
}
