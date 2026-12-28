//! Session log naming and retention.

/// Sessions kept on disk per game, including the one being written.
pub const SESSIONS_TO_KEEP: usize = 10;

/// Build a session directory name, `YYYYMMDD_HHMMSS_pPID_GAME`, from the UTC date and time.
#[must_use]
pub fn session_id(date: (u16, u16, u16), time: (u16, u16, u16), pid: u32, game: &str) -> String {
    let ((year, month, day), (hour, minute, second)) = (date, time);
    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}_p{pid}_{game}")
}

/// Extract the game ID from a session log ID. Returns `None` if the ID is invalid.
fn game_id(session_id: &str) -> Option<&str> {
    let (stamp, rest) = session_id.split_at_checked(17)?;
    let stamped = stamp.bytes().zip(b"00000000_000000_p").all(|(b, shape)| {
        if shape.is_ascii_digit() {
            b.is_ascii_digit()
        } else {
            b == *shape
        }
    });
    let (pid, game) = rest.split_once('_')?;
    let digits = !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit());
    let named = !game.is_empty() && game.bytes().all(|b| b.is_ascii_alphanumeric());
    (stamped && digits && named).then_some(game)
}

/// Select session directories among `candidates` to delete so that at most `keep` of `current`'s game remain.
/// Prioritizes the oldest first, and never selects another game's sessions or names that are not session IDs.
#[must_use]
pub fn retention_targets(mut candidates: Vec<String>, current: &str, keep: usize) -> Vec<String> {
    let game = game_id(current);
    candidates.retain(|n| n != current && game.is_some() && game_id(n) == game);
    candidates.sort_unstable();
    // One of the `keep` slots is the session being written.
    let excess = candidates.len().saturating_sub(keep.saturating_sub(1));
    candidates.truncate(excess);
    candidates
}

#[cfg(test)]
mod tests {
    use super::{game_id, retention_targets, session_id};

    #[test]
    fn id_parsing() {
        let id = session_id((2026, 8, 12), (9, 9, 29), 2464, "th15");
        assert_eq!(id, "20260812_090929_p2464_th15");
        assert_eq!(game_id(&id), Some("th15"));
        assert_eq!(game_id("20260812_090929_p2464_th095"), Some("th095"));

        for id in [
            "20260812_090929_p2464",
            "20260812_090929_p2464_",
            "20260812_090929_p_th15",
            "20260812-090929_p1_th15",
            "20260812_090929_p12a_th15",
            "20260812_090929_p1_th15_x",
            "notes",
            "東方の記録フォルダ",
        ] {
            assert_eq!(game_id(id), None, "{id}");
        }
    }

    #[test]
    fn retention_age() {
        let names = [
            "20260101_000000_p1_th15",
            "20260102_000000_p1_th15",
            "20260103_000000_p1_th15",
            "20260104_000000_p1_th15",
            "readme",
            "20260105_000000_p9_th15",
        ];
        let targets = |current, keep| retention_targets(names.map(String::from).into(), current, keep);
        assert_eq!(
            targets("20260105_000000_p9_th15", 3),
            ["20260101_000000_p1_th15", "20260102_000000_p1_th15"]
        );
        assert_eq!(targets("20260105_000000_p9_th15", 1).len(), 4);
        assert_eq!(targets("20260105_000000_p9_th15", 10).len(), 0);
        assert_eq!(targets("20260106_000000_p1_th15", 0).len(), 5);
        assert_eq!(targets("notes", 0).len(), 0);
    }

    #[test]
    fn retention_multiple_games() {
        let mut names: Vec<_> = (1..=12)
            .flat_map(|day| ["th10", "th15"].map(|game| format!("202601{day:02}_000000_p1_{game}")))
            .collect();
        names.push("20250101_000000_p1".into());
        let targets = retention_targets(names, "20260201_000000_p7_th15", 10);
        assert_eq!(
            targets,
            [
                "20260101_000000_p1_th15",
                "20260102_000000_p1_th15",
                "20260103_000000_p1_th15"
            ]
        );
    }
}
