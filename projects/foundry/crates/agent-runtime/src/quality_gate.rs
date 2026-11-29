//! Deterministic quality-gate decisions.
//!
//! The four quality reviewers guard L2..L5. Only the first
//! `min(4, current_level + 1)` reviewers may reject a round. Reviewers outside
//! that budget still write comments, but the round proceeds.
//!
//! Levels are cumulative, so the candidate level is the highest level reached
//! by an uninterrupted clean prefix.

/// The four reviewers, in order. Reviewer 1 guards L2, reviewer 4 guards L5.
pub const QUALITY_REVIEWERS: u8 = 4;
pub const MAX_STORED_LEVEL: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityReviewOutcome {
    /// No comments for this reviewer.
    Approved,
    /// Comments, but the reviewer is outside the blocking budget.
    ApprovedWithComments,
    /// Comments inside the blocking budget.
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QualityGate {
    current_level: u8,
    prefix_clean: bool,
    candidate_level: u8,
}

impl QualityGate {
    /// `current_level` is the stored project level: 0 = L1, 4 = L5.
    pub fn new(current_level: u8) -> Self {
        let current_level = current_level.min(MAX_STORED_LEVEL);
        Self {
            current_level,
            prefix_clean: true,
            candidate_level: current_level,
        }
    }

    pub fn current_level(self) -> u8 {
        self.current_level
    }

    pub fn candidate_level(self) -> u8 {
        self.candidate_level
    }

    pub fn prefix_clean(self) -> bool {
        self.prefix_clean
    }

    /// Reviewers whose comments can block this round.
    pub fn blocking_reviewers(self) -> u8 {
        (self.current_level + 1).min(QUALITY_REVIEWERS)
    }

    /// Apply one reviewer's result.
    ///
    /// `reviewer_index` is 1..=4. `has_comments` means the reviewer wrote at
    /// least one open comment against the stage.
    pub fn review(&mut self, reviewer_index: u8, has_comments: bool) -> QualityReviewOutcome {
        assert!(
            (1..=QUALITY_REVIEWERS).contains(&reviewer_index),
            "reviewer index must be 1..=4"
        );
        if has_comments {
            self.prefix_clean = false;
            if reviewer_index <= self.blocking_reviewers() {
                QualityReviewOutcome::Rejected
            } else {
                QualityReviewOutcome::ApprovedWithComments
            }
        } else {
            if self.prefix_clean {
                self.candidate_level = self.candidate_level.max(reviewer_index);
            }
            QualityReviewOutcome::Approved
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_l1_only_first_reviewer_blocks() {
        let mut gate = QualityGate::new(0);
        assert_eq!(gate.blocking_reviewers(), 1);
        assert_eq!(
            gate.review(2, true),
            QualityReviewOutcome::ApprovedWithComments
        );
        assert_eq!(gate.review(1, true), QualityReviewOutcome::Rejected);
    }

    #[test]
    fn comments_break_the_clean_prefix() {
        let mut gate = QualityGate::new(0);
        assert_eq!(gate.blocking_reviewers(), 1);
        assert_eq!(gate.review(1, false), QualityReviewOutcome::Approved);
        assert_eq!(gate.candidate_level(), 1);
        // Reviewer 2 is outside the blocking budget, but its comments still
        // break the clean prefix.
        assert_eq!(
            gate.review(2, true),
            QualityReviewOutcome::ApprovedWithComments
        );
        assert_eq!(gate.candidate_level(), 1);
        // A later clean reviewer cannot skip the failed L3 gate.
        assert_eq!(gate.review(3, false), QualityReviewOutcome::Approved);
        assert_eq!(gate.candidate_level(), 1);
    }

    #[test]
    fn clean_prefix_raises_level() {
        let mut gate = QualityGate::new(0);
        for index in 1..=4 {
            assert_eq!(gate.review(index, false), QualityReviewOutcome::Approved);
            assert_eq!(gate.candidate_level(), index);
        }
        assert_eq!(gate.candidate_level(), 4);
    }

    #[test]
    fn level_never_drops() {
        let mut gate = QualityGate::new(3);
        assert_eq!(gate.review(1, false), QualityReviewOutcome::Approved);
        assert_eq!(gate.candidate_level(), 3);
        assert_eq!(gate.review(4, false), QualityReviewOutcome::Approved);
        assert_eq!(gate.candidate_level(), 4);
    }

    #[test]
    fn non_blocking_comments_do_not_reject() {
        let mut gate = QualityGate::new(0);
        assert_eq!(
            gate.review(3, true),
            QualityReviewOutcome::ApprovedWithComments
        );
        assert_eq!(gate.candidate_level(), 0);
    }
}
