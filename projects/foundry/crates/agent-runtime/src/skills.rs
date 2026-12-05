//! Code-owned skill prompts.
//!
//! A skill is an ID mapped to one prompt file. Agent definitions list skill
//! IDs; the runtime appends every configured skill to the base system prompt.

use std::collections::HashSet;
use std::fmt;

pub struct Skill {
    pub id: &'static str,
    pub prompt: &'static str,
}

const SKILLS: &[Skill] = &[
    Skill {
        id: "arche",
        prompt: include_str!("../skills/arche.md"),
    },
    Skill {
        id: "design-writing",
        prompt: include_str!("../skills/design-writing.md"),
    },
    Skill {
        id: "design-draft",
        prompt: include_str!("../skills/design-draft.md"),
    },
    Skill {
        id: "design-content-review",
        prompt: include_str!("../skills/design-content-review.md"),
    },
    Skill {
        id: "code-summary",
        prompt: include_str!("../skills/code-summary.md"),
    },
    Skill {
        id: "design-consistency",
        prompt: include_str!("../skills/design-consistency.md"),
    },
    Skill {
        id: "issue-loop",
        prompt: include_str!("../skills/issue-loop.md"),
    },
    Skill {
        id: "code-inspection",
        prompt: include_str!("../skills/code-inspection.md"),
    },
    Skill {
        id: "project-document-writing-guide",
        prompt: include_str!("../../../docs/design/project-document-writing-guide.md"),
    },
    Skill {
        id: "requirements-arche",
        prompt: include_str!("../skills/requirements-arche.md"),
    },
    Skill {
        id: "requirements-arche-review",
        prompt: include_str!("../skills/requirements-arche-review.md"),
    },
    Skill {
        id: "development-record",
        prompt: include_str!("../skills/development-record.md"),
    },
    Skill {
        id: "development-review",
        prompt: include_str!("../skills/development-review.md"),
    },
    Skill {
        id: "test-plan-writing-guide",
        prompt: include_str!("../skills/test-plan-writing-guide.md"),
    },
    Skill {
        id: "test-execution",
        prompt: include_str!("../skills/test-execution.md"),
    },
    Skill {
        id: "test-report-review",
        prompt: include_str!("../skills/test-report-review.md"),
    },
    Skill {
        id: "project-document-writing",
        prompt: include_str!("../skills/project-document-writing.md"),
    },
    Skill {
        id: "style-review",
        prompt: include_str!("../skills/style-review.md"),
    },
    Skill {
        id: "project-document-content-review",
        prompt: include_str!("../skills/project-document-content-review.md"),
    },
    Skill {
        id: "project-clarification",
        prompt: include_str!("../skills/project-clarification.md"),
    },
];

pub fn skill(id: &str) -> Option<&'static Skill> {
    SKILLS.iter().find(|skill| skill.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillError(pub String);

impl fmt::Display for SkillError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown skill: {}", self.0)
    }
}

impl std::error::Error for SkillError {}

/// The skill registry Foundry installs when a graph node has no skills of its own.
///
/// Foundry hands skill text to the model by appending it to the system prompt
/// (`compose_system_prompt`), so the per-node `graph_agent::SkillRegistry` seam is never
/// answered. Every graph node used to declare its own empty copy of this type; one
/// definition keeps that seam in one place, so a real registry can be installed by
/// changing a single line.
pub struct NoSkills;

impl graph_agent::SkillRegistry for NoSkills {
    fn prompt(&self, _id: &str) -> Result<Option<String>, graph_agent::SkillError> {
        Ok(None)
    }
}

/// Append every configured skill to the base prompt. Unknown skill IDs are an
/// error: a configured skill must never be silently dropped.
pub fn compose_system_prompt(base: &str, skills: &[String]) -> Result<String, SkillError> {
    if skills.is_empty() {
        return Ok(base.to_string());
    }
    let mut out = base.trim_end().to_string();
    out.push_str("\n\n## Skills\n");
    let mut seen = HashSet::new();
    for id in skills {
        if !seen.insert(id.as_str()) {
            continue;
        }
        let skill = skill(id).ok_or_else(|| SkillError(id.clone()))?;
        out.push_str("\n### ");
        out.push_str(skill.id);
        out.push_str("\n\n");
        out.push_str(skill.prompt.trim());
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_configured_skill() {
        let prompt = compose_system_prompt("base", &["arche".to_string()]).unwrap();
        assert!(prompt.starts_with("base"));
        assert!(prompt.contains("## Skills"));
        assert!(prompt.contains("### arche"));
    }

    #[test]
    fn appends_project_document_writing_guide() {
        let prompt =
            compose_system_prompt("base", &["project-document-writing-guide".to_string()]).unwrap();
        assert!(prompt.contains("### project-document-writing-guide"));
        assert!(prompt.contains("项目文档写作说明书"));
    }

    #[test]
    fn appends_project_document_writing_skill() {
        let prompt =
            compose_system_prompt("base", &["project-document-writing".to_string()]).unwrap();
        assert!(prompt.contains("### project-document-writing"));
        assert!(prompt.contains("项目文档撰写技能"));
    }

    #[test]
    fn appends_style_review_skill() {
        let prompt = compose_system_prompt("base", &["style-review".to_string()]).unwrap();
        assert!(prompt.contains("### style-review"));
        assert!(prompt.contains("文风审查技能"));
    }

    #[test]
    fn appends_project_document_content_review_skill() {
        let prompt =
            compose_system_prompt("base", &["project-document-content-review".to_string()])
                .unwrap();
        assert!(prompt.contains("### project-document-content-review"));
        assert!(prompt.contains("项目说明书内容审查技能"));
    }

    #[test]
    fn appends_project_clarification_skill() {
        let prompt = compose_system_prompt("base", &["project-clarification".to_string()]).unwrap();
        assert!(prompt.contains("### project-clarification"));
        assert!(prompt.contains("项目澄清技能"));
    }

    #[test]
    fn appends_design_development_and_test_skills() {
        for (id, title) in [
            ("development-record", "开发记录技能"),
            ("development-review", "开发记录审查技能"),
            ("test-plan-writing-guide", "测试计划说明书"),
            ("test-execution", "测试执行技能"),
            ("test-report-review", "测试报告审查技能"),
        ] {
            let prompt = compose_system_prompt("base", &[id.to_string()]).unwrap();
            assert!(prompt.contains(&format!("### {id}")));
            assert!(prompt.contains(title));
        }
    }

    #[test]
    fn arche_skill_owns_workspace_preparation() {
        // The checkout is shared between tasks, so "it exists" says nothing about
        // whose clone it is. The rule (validate the remote, then fetch/checkout the
        // project's source branch) lives in the arche skill; skills and prompts that
        // used to inline `arche clone` point at it instead.
        let arche = skill("arche").expect("arche skill");
        assert!(arche.prompt.contains("工作区准备"));
        assert!(arche.prompt.contains("arche remote show"));
        assert!(arche.prompt.contains("arche source checkout"));
        for id in [
            "code-inspection",
            "project-clarification",
            "design-consistency",
        ] {
            let skill = skill(id).expect("skill");
            assert!(
                !skill.prompt.contains("arche clone <"),
                "{id} still inlines the clone step"
            );
        }
        assert!(!crate::prompts::CLARIFY_SYSTEM_PROMPT.contains("arche clone <"));
    }

    #[test]
    fn rejects_unknown_skill() {
        let error = compose_system_prompt("base", &["missing".to_string()]).unwrap_err();
        assert_eq!(error.0, "missing");
    }
    #[test]
    fn appends_design_content_review_skill() {
        let prompt = compose_system_prompt("base", &["design-content-review".to_string()]).unwrap();
        assert!(prompt.contains("### design-content-review"));
        assert!(prompt.contains("设计内容评审技能"));
        assert!(prompt.contains("不要只找设计错误"));
    }

    #[test]
    fn appends_design_writing_skill() {
        let prompt = compose_system_prompt("base", &["design-writing".to_string()]).unwrap();
        assert!(prompt.contains("### design-writing"));
        assert!(prompt.contains("设计文档撰写技能"));
        assert!(prompt.contains("置放"));
        assert!(prompt.contains("只包含常量的枚举"));
        assert!(prompt.contains("变体携带数据的"));
        assert!(prompt.contains("复杂度分治"));
    }

    #[test]
    fn appends_code_summary_skill() {
        let prompt = compose_system_prompt("base", &["code-summary".to_string()]).unwrap();
        assert!(prompt.contains("### code-summary"));
        assert!(prompt.contains("代码总结技能"));
        assert!(prompt.contains("反推设计"));
        assert!(prompt.contains("用户提示词"));
        assert!(prompt.contains("文件总结"));
        assert!(prompt.contains("目录总结"));
        assert!(prompt.contains("文件或目录修改"));
        assert!(prompt.contains("文件 Review"));
        assert!(prompt.contains("目录 Review"));
        assert!(prompt.contains("整体 Review"));
        assert!(prompt.contains("修改阶段"));
        // Which task a call is comes from what the runtime put in the prompt
        // (`sections`, `kind`, the review scope), not from a copy of the prompt
        // text kept in the skill: a copy drifts as soon as a prompt is reworded.
        assert!(prompt.contains("`sections`"));
        assert!(!prompt.contains("当前工作项：kind="));
    }

    #[test]
    fn arche_skill_points_to_help_instead_of_duplicating_it() {
        let skill = skill("arche").expect("arche skill");
        for topic in [
            "arche help requirement",
            "arche help requirement-system",
            "arche help technical",
            "arche help staging",
            "arche help source",
            "arche help remote",
        ] {
            assert!(skill.prompt.contains(topic), "missing {topic}");
        }
        assert!(skill.prompt.contains("以 `arche help` 为准"));
        assert!(!skill.prompt.contains("technical-class"));
        assert!(!skill.prompt.contains("arche source sync"));
        assert!(!skill.prompt.contains("变体携带数据"));
    }

    #[test]
    fn review_skills_require_one_complete_pass() {
        for id in [
            "code-inspection",
            "design-consistency",
            "design-content-review",
            "development-review",
            "project-document-content-review",
            "requirements-arche-review",
            "style-review",
            "test-report-review",
        ] {
            let skill = skill(id).expect("review skill");
            assert!(
                skill.prompt.contains("一次性提出所有发现"),
                "{id} must require one complete review pass"
            );
            assert!(
                skill.prompt.contains("少量问题反复提出"),
                "{id} must explain the rework cost"
            );
        }
    }
}
