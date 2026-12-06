//! Per-file quality scores used to rotate code review candidates.
//!
//! Scores are keyed by the Git blob SHA, not by path: a file that changes gets
//! a new blob and therefore starts again at zero. Each code review level
//! (L1..L4) has its own score from 0 to 25.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Code review levels that own a per-file score.
pub const FILE_QUALITY_LEVELS: [u8; 4] = [1, 2, 3, 4];

/// A file can reach 25 points per level.
pub const FILE_QUALITY_MAX_POINTS: u8 = 25;

/// One successful review adds five points.
pub const FILE_QUALITY_AWARD_POINTS: u8 = 5;

/// Stored score for one blob at one review level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileQualityScoreDAO {
    pub project_id: Uuid,
    pub blob_sha: String,
    pub level: u8,
    pub score: u8,
}

impl FileQualityScoreDAO {
    pub fn validate(&self) -> Result<(), String> {
        if !FILE_QUALITY_LEVELS.contains(&self.level) {
            return Err(format!(
                "file quality level {} is outside 1..=4",
                self.level
            ));
        }
        if !valid_blob_sha(&self.blob_sha) {
            return Err(format!("invalid Git blob SHA: {}", self.blob_sha));
        }
        if self.score > FILE_QUALITY_MAX_POINTS {
            return Err(format!(
                "file quality score {} is outside 0..=25",
                self.score
            ));
        }
        Ok(())
    }
}

/// Git object names are SHA-1 (40 hex) or SHA-256 (64 hex).
pub fn valid_blob_sha(blob_sha: &str) -> bool {
    matches!(blob_sha.len(), 40 | 64) && blob_sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_shas_are_full_hex_objects() {
        assert!(valid_blob_sha(&"a".repeat(40)));
        assert!(valid_blob_sha(&"b".repeat(64)));
        assert!(!valid_blob_sha(&"a".repeat(39)));
        assert!(!valid_blob_sha(&"z".repeat(40)));
        assert!(!valid_blob_sha(""));
    }

    #[test]
    fn score_validation_rejects_unknown_levels() {
        let score = FileQualityScoreDAO {
            project_id: Uuid::nil(),
            blob_sha: "a".repeat(40),
            level: 5,
            score: 5,
        };
        assert!(score.validate().is_err());
    }
}
