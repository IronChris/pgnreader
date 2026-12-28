//! Tutor mode — guess-the-move training on a game's PGN main line.
//!
//! Pure logic, no egui/engine dependencies (the `src/clock.rs` pattern):
//! the App owns a [`TutorSession`], routes board moves through
//! [`TutorSession::submit`], and renders the feedback. Design record:
//! handoff.md "TUTOR MODE — DESIGN SKETCH" (v1: main line only; sideline
//! guessing is a later phase, after the culling decision).
//!
//! The model: the session knows the mainline's expected SAN per ply. The
//! cursor sits on ply `k`; the user must play `expected_san[k]`. A correct
//! move advances; a wrong move is REJECTED (the App does not branch —
//! tutor suspends free play) and may be retried or revealed (a reveal
//! counts as a miss and advances). Stepping back with ← allows
//! re-guessing an earlier ply without double-counting (the outcome vec is
//! truncated on retreat).

/// The outcome of one ply's attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trial {
    /// Guessed correctly on the first try at this ply.
    Correct,
    /// Guessed wrong, then retried (the retry's outcome is recorded when
    /// it lands — a wrong-then-correct ply counts as Correct with the
    /// miss remembered separately, SCID-style).
    WrongRetry,
    /// The move was revealed ("Show move") — a miss that advances.
    Revealed,
}

/// What [`TutorSession::submit`] decided about a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The move was correct; the cursor advanced.
    Correct,
    /// The move was wrong; the cursor did NOT advance (retry allowed).
    Wrong,
    /// The ply was already settled (correct or revealed) — the move is
    /// ignored (the App should advance instead).
    AlreadyDone,
}

/// One guessing session over a game's main line.
#[derive(Debug, Clone)]
pub struct TutorSession {
    /// Identity of the trained game (library id or a content hash) — the
    /// App ends the session when the loaded game changes.
    pub game_id: String,
    /// The expected SAN per ply (index 0 = the first mainline move).
    expected: Vec<String>,
    /// The per-ply outcome (len <= expected.len(); a ply is settled when
    /// the vec has an entry for it).
    outcomes: Vec<Trial>,
    /// Misses per ply (wrong attempts before the ply was settled) — the
    /// score counts settled plies; misses are informational.
    misses: Vec<u32>,
    /// The cursor: the index of the ply being guessed (== outcomes.len()
    /// while guessing; the session is complete when it reaches
    /// `expected.len()`).
    cursor: usize,
    /// Whether the current ply had a wrong attempt (drives the "retry"
    /// feedback; reset when the ply is settled or retreated past).
    wrong_attempted: bool,
    /// The node indices the session's line runs through (root first). Set
    /// by the App at session start (mainline chain, or root→branch prefix +
    /// variation chain); empty when unset (the App then falls back to the
    /// mainline chain — the pre-variation behavior).
    line_nodes: Vec<usize>,
}

impl TutorSession {
    /// Start a session for the given expected-move list.
    pub fn new(game_id: impl Into<String>, expected: Vec<String>) -> Self {
        TutorSession {
            game_id: game_id.into(),
            expected,
            outcomes: Vec::new(),
            misses: Vec::new(),
            cursor: 0,
            wrong_attempted: false,
            line_nodes: Vec::new(),
        }
    }

    /// The SAN the user must play at the current cursor.
    pub fn expected_san(&self) -> Option<&str> {
        self.expected.get(self.cursor).map(String::as_str)
    }

    /// The WHOLE expected line (every ply's SAN, in order) — what the
    /// spaced-repetition schedule stores for the line (the library's
    /// `lines` table keys on the sha256 of this sequence).
    pub fn expected_sans(&self) -> Vec<String> {
        self.expected.clone()
    }

    /// The node index the cursor should sit on (the App keeps the board
    /// cursor in sync: root = index 0).
    pub fn cursor_node(&self) -> usize {
        self.cursor
    }

    /// The node indices the session's line runs through (the App builds
    /// them when the session starts: a MAIN-LINE session gets the mainline
    /// chain, a VARIATION session the root→branch prefix + the variation's
    /// chain). `tutor_sync_cursor` parks the board on `nodes[line[cursor]]`
    /// — for a variation session the cursor must walk THAT line, not the
    /// mainline (the two diverge after the branch point).
    pub fn set_line_nodes(&mut self, nodes: Vec<usize>) {
        self.line_nodes = nodes;
    }

    /// The session's line node indices (see [`Self::set_line_nodes`]).
    pub fn line_nodes(&self) -> &[usize] {
        &self.line_nodes
    }

    /// Judge a move against the expected SAN. Correct: the ply is settled
    /// (Correct) and the cursor advances. Wrong: a miss is recorded for
    /// the ply and the cursor does NOT advance (retry allowed). Moves for
    /// an already-settled ply are ignored (`AlreadyDone`).
    pub fn submit(&mut self, san: &str) -> Outcome {
        let Some(expected) = self.expected_san() else {
            return Outcome::AlreadyDone;
        };
        if san == expected {
            self.outcomes.push(Trial::Correct);
            self.misses.push(self.misses.last().copied().unwrap_or(0));
            self.cursor = self.outcomes.len();
            self.wrong_attempted = false;
            Outcome::Correct
        } else {
            // A wrong attempt: remember it for this ply (the miss count),
            // do NOT settle the ply. The miss vec is padded to the cursor
            // so the current ply always has a slot.
            while self.misses.len() < self.cursor {
                self.misses.push(0);
            }
            if self.wrong_attempted {
                if let Some(last) = self.misses.last_mut() {
                    *last += 1;
                }
            } else {
                self.misses.push(1);
                self.wrong_attempted = true;
            }
            Outcome::Wrong
        }
    }

    /// Reveal the current ply's move ("Show move"): a miss that SETTLES
    /// the ply and advances. No-op when the ply is already settled.
    pub fn reveal(&mut self) {
        if self.expected_san().is_none() {
            return;
        }
        self.outcomes.push(Trial::Revealed);
        // The reveal itself is not a "miss" beyond the wrong attempts; the
        // ply counts as not-correct either way (score = Correct count).
        self.misses.push(self.misses.last().copied().unwrap_or(0));
        self.cursor = self.outcomes.len();
        self.wrong_attempted = false;
    }

    /// Retreat the cursor one ply (the ← key): the retreated ply becomes
    /// guessable AGAIN, and its previous outcome is dropped (re-guessing
    /// does not double-count). Returns false at the root.
    pub fn retreat(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        self.outcomes.truncate(self.cursor);
        self.misses.truncate(self.cursor);
        self.wrong_attempted = false;
        true
    }

    /// Whether the current ply had a wrong attempt (the feedback flag).
    pub fn wrong_attempted(&self) -> bool {
        self.wrong_attempted
    }

    /// (correct, total) — the score over SETTLED plies.
    pub fn score(&self) -> (usize, usize) {
        let correct = self
            .outcomes
            .iter()
            .filter(|&&t| t == Trial::Correct)
            .count();
        (correct, self.outcomes.len())
    }

    /// True when every ply is settled (correct or revealed).
    pub fn is_complete(&self) -> bool {
        self.cursor >= self.expected.len()
    }

    /// The number of plies in the line.
    pub fn total(&self) -> usize {
        self.expected.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> TutorSession {
        TutorSession::new(
            "g1",
            vec!["e4".into(), "e5".into(), "Nf3".into(), "Nc6".into()],
        )
    }

    #[test]
    fn correct_advances_and_scores() {
        let mut t = session();
        assert_eq!(t.expected_san(), Some("e4"));
        assert_eq!(t.submit("e4"), Outcome::Correct);
        assert_eq!(t.expected_san(), Some("e5"));
        assert_eq!(t.score(), (1, 1));
        assert!(!t.is_complete());
        t.submit("e5");
        t.submit("Nf3");
        t.submit("Nc6");
        assert!(t.is_complete());
        assert_eq!(t.score(), (4, 4));
        // Moves past the end are ignored.
        assert_eq!(t.submit("d5"), Outcome::AlreadyDone);
    }

    #[test]
    fn wrong_is_rejected_and_retryable() {
        let mut t = session();
        assert_eq!(t.submit("d4"), Outcome::Wrong);
        assert_eq!(t.expected_san(), Some("e4"), "the cursor does NOT advance");
        assert!(t.wrong_attempted());
        assert_eq!(t.score(), (0, 0), "nothing settled yet");
        // The retry lands.
        assert_eq!(t.submit("e4"), Outcome::Correct);
        assert_eq!(t.score(), (1, 1));
        assert!(!t.wrong_attempted());
    }

    #[test]
    fn reveal_counts_as_a_miss_and_advances() {
        let mut t = session();
        t.submit("d4"); // wrong
        t.reveal();
        assert_eq!(t.expected_san(), Some("e5"));
        assert_eq!(t.score(), (0, 1), "the revealed ply is not correct");
        assert_eq!(t.outcomes[0], Trial::Revealed);
    }

    #[test]
    fn retreat_allows_reguess_without_double_counting() {
        let mut t = session();
        t.submit("e4"); // correct, ply 0 settled
        t.submit("e5"); // correct, ply 1 settled
        assert_eq!(t.score(), (2, 2));
        assert!(t.retreat());
        assert_eq!(t.expected_san(), Some("e5"), "back to ply 1");
        assert_eq!(t.score(), (1, 1), "the retreated ply is un-settled");
        // Re-guess it wrong then right: still one settled ply, no double.
        assert_eq!(t.submit("d5"), Outcome::Wrong);
        assert_eq!(t.submit("e5"), Outcome::Correct);
        assert_eq!(t.score(), (2, 2));
        // Retreat at the root is a no-op.
        let mut t2 = session();
        assert!(!t2.retreat());
        let _ = t;
    }

    #[test]
    fn empty_line_is_complete_immediately() {
        let mut t = TutorSession::new("g2", vec![]);
        assert!(t.is_complete());
        assert_eq!(t.score(), (0, 0));
        assert_eq!(t.expected_san(), None);
        t.reveal(); // no-op
        assert_eq!(t.score(), (0, 0));
    }
}
