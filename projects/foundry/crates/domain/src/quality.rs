//! Project quality levels and review thresholds.
//!
//! Stored levels are 0..4:
//!
//! ```text
//! 0 = L1, 1 = L2, 2 = L3, 3 = L4, 4 = L5
//! ```
//!
//! L1 is the initial state. The four quality reviewers guard L2..L5.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_STORED_LEVEL: u8 = 4;
pub const QUALITY_REVIEWERS: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityStage {
    Requirement,
    Interaction,
    Visual,
    Architecture,
    Detail,
    Code,
    Product,
}

impl QualityStage {
    pub const ALL: [Self; 7] = [
        Self::Requirement,
        Self::Interaction,
        Self::Visual,
        Self::Architecture,
        Self::Detail,
        Self::Code,
        Self::Product,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Requirement => "requirement",
            Self::Interaction => "interaction",
            Self::Visual => "visual",
            Self::Architecture => "architecture",
            Self::Detail => "detail",
            Self::Code => "code",
            Self::Product => "product",
        }
    }

    pub const fn column(self) -> &'static str {
        self.as_str()
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|stage| stage.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectQuality {
    pub requirement: u8,
    pub interaction: u8,
    pub visual: u8,
    pub architecture: u8,
    pub detail: u8,
    pub code: u8,
    pub product: u8,
}

impl ProjectQuality {
    pub fn level(&self, stage: QualityStage) -> u8 {
        match stage {
            QualityStage::Requirement => self.requirement,
            QualityStage::Interaction => self.interaction,
            QualityStage::Visual => self.visual,
            QualityStage::Architecture => self.architecture,
            QualityStage::Detail => self.detail,
            QualityStage::Code => self.code,
            QualityStage::Product => self.product,
        }
    }

    pub fn level_mut(&mut self, stage: QualityStage) -> &mut u8 {
        match stage {
            QualityStage::Requirement => &mut self.requirement,
            QualityStage::Interaction => &mut self.interaction,
            QualityStage::Visual => &mut self.visual,
            QualityStage::Architecture => &mut self.architecture,
            QualityStage::Detail => &mut self.detail,
            QualityStage::Code => &mut self.code,
            QualityStage::Product => &mut self.product,
        }
    }

    /// Set a level exactly. Callers decide whether a drop is allowed.
    pub fn set_level(&mut self, stage: QualityStage, level: u8) -> Result<(), String> {
        if level > MAX_STORED_LEVEL {
            return Err(format!("quality level {level} is outside 0..=4"));
        }
        *self.level_mut(stage) = level;
        Ok(())
    }

    /// Raise a level but never lower it. Returns whether the level changed.
    pub fn raise_to(&mut self, stage: QualityStage, level: u8) -> Result<bool, String> {
        if level > MAX_STORED_LEVEL {
            return Err(format!("quality level {level} is outside 0..=4"));
        }
        let current = self.level_mut(stage);
        if level > *current {
            *current = level;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Number of reviewers whose comments may block a work round.
    ///
    /// Stored L1 (0) lets only reviewer 1 block; stored L4/L5 lets all four.
    pub fn blocking_reviewers(&self, stage: QualityStage) -> u8 {
        (self.level(stage) + 1).min(QUALITY_REVIEWERS)
    }

    /// Reviewer `index` (1..=4) guards stored level `index` (L2..=L5).
    pub fn reviewer_level(index: u8) -> Option<u8> {
        (1..=QUALITY_REVIEWERS).contains(&index).then_some(index)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectQualityHistory {
    pub id: Uuid,
    pub project_id: Uuid,
    pub stage: QualityStage,
    pub old_level: u8,
    pub new_level: u8,
    pub source: String,
    pub task_id: Option<Uuid>,
    pub evidence: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: time::OffsetDateTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_levels_start_at_l1() {
        let quality = ProjectQuality::default();
        assert_eq!(quality.level(QualityStage::Requirement), 0);
        assert_eq!(quality.blocking_reviewers(QualityStage::Requirement), 1);
    }

    #[test]
    fn blocking_reviewers_follow_current_level() {
        for (level, expected) in [(0, 1), (1, 2), (2, 3), (3, 4), (4, 4)] {
            let mut quality = ProjectQuality::default();
            quality
                .set_level(QualityStage::Code, level)
                .expect("valid level");
            assert_eq!(quality.blocking_reviewers(QualityStage::Code), expected);
        }
    }

    #[test]
    fn raise_to_never_lowers() {
        let mut quality = ProjectQuality::default();
        quality
            .set_level(QualityStage::Visual, 3)
            .expect("valid level");
        assert!(!quality.raise_to(QualityStage::Visual, 2).unwrap());
        assert_eq!(quality.level(QualityStage::Visual), 3);
        assert!(quality.raise_to(QualityStage::Visual, 4).unwrap());
        assert_eq!(quality.level(QualityStage::Visual), 4);
    }

    #[test]
    fn reviewer_indices_map_to_stored_levels() {
        assert_eq!(ProjectQuality::reviewer_level(0), None);
        assert_eq!(ProjectQuality::reviewer_level(1), Some(1));
        assert_eq!(ProjectQuality::reviewer_level(4), Some(4));
        assert_eq!(ProjectQuality::reviewer_level(5), None);
    }
}
