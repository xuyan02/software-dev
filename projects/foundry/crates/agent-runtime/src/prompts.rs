//! Shared system prompts.

/// 项目澄清智能体的默认系统提示词。
pub const CLARIFY_SYSTEM_PROMPT: &str = include_str!("../prompts/project-clarification/system.md");

/// 需求评审三个阶段（定义 / 内容 / 文风）共用的评审协议。
///
/// 工作区纪律、读不全时的失败出口、把整个需求空间读完的方法与输出契约对三个
/// 阶段完全相同，而且必须逐字相同（门禁只看「本轮新增的 open 评论」，任何一版
/// 少了失败出口都会把「没读完」变成「通过」）。这段文本因此只写一次，由
/// [`requirement_review_system`] 拼在每个阶段的系统提示词之前。
pub const REQUIREMENT_REVIEW_PROTOCOL: &str =
    include_str!("../prompts/shared/requirement-review-protocol.md");

/// 拼出某个需求评审阶段的系统提示词：共用协议 + 该阶段独有的检查清单。
pub fn requirement_review_system(stage: &str) -> String {
    format!("{REQUIREMENT_REVIEW_PROTOCOL}\n\n{stage}")
}
