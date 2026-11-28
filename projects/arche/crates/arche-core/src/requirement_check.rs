//! Field validation for the requirement space.
//!
//! The checker walks every requirement object and validates the fields
//! documented in `arche help requirement-*`: required fields must be present
//! and non-empty, references must point to the documented object kinds, and
//! enum-like numeric fields must be in their documented ranges. Diagnostics are
//! rendered in a compiler-like block so agents can fix them one by one.

use crate::frequency::frequency_slug;
use crate::function_type::function_type_slug;
use crate::hash::ObjectHash;
use crate::object::{
    DocumentList, DocumentParagraphList, DocumentText, Object, ObjectKind, ObjectList,
    RequirementFunction, RequirementModule, RequirementRoot, RequirementStory, RequirementSystem,
    RequirementUser,
};
use crate::priority::priority_slug;
use crate::repo::Repository;
use anyhow::Result;
use std::collections::BTreeSet;

const REQUIREMENT_TOPIC: &str = "requirement";
const USER_TOPIC: &str = "requirement-user";
const STORY_TOPIC: &str = "requirement-story";
const SYSTEM_TOPIC: &str = "requirement-system";
const MODULE_TOPIC: &str = "requirement-module";
const FUNCTION_TOPIC: &str = "requirement-function";

pub fn check(repo: &Repository) -> Result<Vec<String>> {
    let mut checker = Checker {
        repo,
        diagnostics: Vec::new(),
    };
    for (_, hash) in repo.worktree_snapshot()?.entries() {
        let object = repo.read(*hash)?;
        if !is_requirement_object(&object) {
            continue;
        }
        let qname = repo.resolve(object.qname())?;
        checker.object(&qname, &object);
    }
    Ok(checker.finish())
}

fn is_requirement_object(object: &Object) -> bool {
    matches!(
        object,
        Object::RequirementRoot(_)
            | Object::RequirementUser(_)
            | Object::RequirementStory(_)
            | Object::RequirementSystem(_)
            | Object::RequirementModule(_)
            | Object::RequirementFunction(_)
    )
}

struct Checker<'a> {
    repo: &'a Repository,
    diagnostics: Vec<Diagnostic>,
}

#[allow(clippy::too_many_arguments)]
impl Checker<'_> {
    fn finish(mut self) -> Vec<String> {
        self.diagnostics.sort_by(|left, right| {
            (&left.qname, left.field.as_str(), left.code, &left.message).cmp(&(
                &right.qname,
                right.field.as_str(),
                right.code,
                &right.message,
            ))
        });
        self.diagnostics
            .into_iter()
            .map(|diagnostic| diagnostic.render())
            .collect()
    }

    fn object(&mut self, qname: &str, object: &Object) {
        match object {
            Object::RequirementRoot(value) => self.root(qname, value),
            Object::RequirementUser(value) => self.user(qname, value),
            Object::RequirementStory(value) => self.story(qname, value),
            Object::RequirementSystem(value) => self.system(qname, value),
            Object::RequirementModule(value) => self.module(qname, value),
            Object::RequirementFunction(value) => self.function(qname, value),
            _ => {}
        }
    }

    fn root(&mut self, qname: &str, object: &RequirementRoot) {
        self.parent(
            qname,
            ObjectKind::RequirementRoot,
            object.parent().get(),
            ObjectKind::Root,
            REQUIREMENT_TOPIC,
        );
        self.object_list(
            qname,
            ObjectKind::RequirementRoot,
            "user",
            object.user().get(),
            true,
            false,
            ObjectKind::RequirementUser,
            REQUIREMENT_TOPIC,
        );
        self.object_list(
            qname,
            ObjectKind::RequirementRoot,
            "story",
            object.story().get(),
            true,
            false,
            ObjectKind::RequirementStory,
            REQUIREMENT_TOPIC,
        );
        self.object_list(
            qname,
            ObjectKind::RequirementRoot,
            "system",
            object.system().get(),
            true,
            false,
            ObjectKind::RequirementSystem,
            REQUIREMENT_TOPIC,
        );
    }

    fn user(&mut self, qname: &str, object: &RequirementUser) {
        self.parent(
            qname,
            ObjectKind::RequirementUser,
            object.parent().get(),
            ObjectKind::RequirementRoot,
            USER_TOPIC,
        );
        self.string(
            qname,
            ObjectKind::RequirementUser,
            "display_name",
            object.display_name(),
            true,
            USER_TOPIC,
        );
        self.string(
            qname,
            ObjectKind::RequirementUser,
            "occupation",
            object.occupation(),
            true,
            USER_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementUser,
            "situations",
            object.situations().get(),
            true,
            true,
            USER_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementUser,
            "hobbies",
            object.hobbies().get(),
            false,
            false,
            USER_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementUser,
            "needs",
            object.needs().get(),
            true,
            true,
            USER_TOPIC,
        );
        self.enum_value(
            qname,
            ObjectKind::RequirementUser,
            "priority",
            object.priority(),
            true,
            "core | primary | secondary | peripheral（1..=4）",
            priority_slug(object.priority()),
            USER_TOPIC,
        );
        self.symbol_list(
            qname,
            ObjectKind::RequirementUser,
            "stories",
            object.stories().as_slice(),
            true,
            ObjectKind::RequirementStory,
            USER_TOPIC,
        );
    }

    fn story(&mut self, qname: &str, object: &RequirementStory) {
        self.parent(
            qname,
            ObjectKind::RequirementStory,
            object.parent().get(),
            ObjectKind::RequirementRoot,
            STORY_TOPIC,
        );
        self.string(
            qname,
            ObjectKind::RequirementStory,
            "display_name",
            object.display_name(),
            true,
            STORY_TOPIC,
        );
        let protagonist = self.reference(
            qname,
            ObjectKind::RequirementStory,
            "protagonist",
            object.protagonist().get(),
            ObjectKind::RequirementUser,
            true,
            STORY_TOPIC,
        );
        let supporters = self.symbol_list(
            qname,
            ObjectKind::RequirementStory,
            "supporters",
            object.supporters().as_slice(),
            false,
            ObjectKind::RequirementUser,
            STORY_TOPIC,
        );
        if let (Some(protagonist), Some(supporters)) = (protagonist, supporters)
            && supporters.contains(&protagonist)
        {
            self.error(
                qname,
                ObjectKind::RequirementStory,
                "protagonist",
                "protagonist-in-supporters",
                "主角不能同时出现在 supporters 中",
                "protagonist 只能写一个用户，且不能重复写进 supporters",
                protagonist,
                STORY_TOPIC,
            );
        }
        self.document_list(
            qname,
            ObjectKind::RequirementStory,
            "preconditions",
            object.preconditions().get(),
            false,
            false,
            STORY_TOPIC,
        );
        self.enum_value(
            qname,
            ObjectKind::RequirementStory,
            "frequency",
            object.frequency(),
            false,
            "always | often | sometimes | rarely（1..=4）",
            frequency_slug(object.frequency()),
            STORY_TOPIC,
        );
        self.paragraph_list(
            qname,
            ObjectKind::RequirementStory,
            "narrative",
            object.narrative().get(),
            true,
            true,
            &[ObjectKind::DocumentText],
            STORY_TOPIC,
        );
        self.symbol_list(
            qname,
            ObjectKind::RequirementStory,
            "functions",
            object.functions().as_slice(),
            true,
            ObjectKind::RequirementFunction,
            STORY_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementStory,
            "requirement",
            object.requirement().get(),
            true,
            true,
            STORY_TOPIC,
        );
    }

    fn system(&mut self, qname: &str, object: &RequirementSystem) {
        self.parent(
            qname,
            ObjectKind::RequirementSystem,
            object.parent().get(),
            ObjectKind::RequirementRoot,
            SYSTEM_TOPIC,
        );
        self.string(
            qname,
            ObjectKind::RequirementSystem,
            "display_name",
            object.display_name(),
            true,
            SYSTEM_TOPIC,
        );
        self.document_text(
            qname,
            ObjectKind::RequirementSystem,
            "position",
            object.position().get(),
            true,
            SYSTEM_TOPIC,
        );
        self.document_text(
            qname,
            ObjectKind::RequirementSystem,
            "app_form",
            object.app_form().get(),
            true,
            SYSTEM_TOPIC,
        );
        self.symbol_list(
            qname,
            ObjectKind::RequirementSystem,
            "users",
            object.users().as_slice(),
            true,
            ObjectKind::RequirementUser,
            SYSTEM_TOPIC,
        );
        self.object_list(
            qname,
            ObjectKind::RequirementSystem,
            "modules",
            object.modules().get(),
            true,
            true,
            ObjectKind::RequirementModule,
            SYSTEM_TOPIC,
        );
    }

    fn module(&mut self, qname: &str, object: &RequirementModule) {
        self.parent(
            qname,
            ObjectKind::RequirementModule,
            object.parent().get(),
            ObjectKind::RequirementSystem,
            MODULE_TOPIC,
        );
        self.string(
            qname,
            ObjectKind::RequirementModule,
            "display_name",
            object.display_name(),
            true,
            MODULE_TOPIC,
        );
        self.document_text(
            qname,
            ObjectKind::RequirementModule,
            "position",
            object.position().get(),
            true,
            MODULE_TOPIC,
        );
        self.object_list(
            qname,
            ObjectKind::RequirementModule,
            "functions",
            object.functions().get(),
            true,
            true,
            ObjectKind::RequirementFunction,
            MODULE_TOPIC,
        );
    }

    fn function(&mut self, qname: &str, object: &RequirementFunction) {
        self.parent(
            qname,
            ObjectKind::RequirementFunction,
            object.parent().get(),
            ObjectKind::RequirementModule,
            FUNCTION_TOPIC,
        );
        self.string(
            qname,
            ObjectKind::RequirementFunction,
            "display_name",
            object.display_name(),
            true,
            FUNCTION_TOPIC,
        );
        let function_type = object.function_type();
        self.enum_value(
            qname,
            ObjectKind::RequirementFunction,
            "type",
            function_type,
            true,
            "operation | action | display | notification（1..=4）",
            function_type_slug(function_type),
            FUNCTION_TOPIC,
        );
        self.document_text(
            qname,
            ObjectKind::RequirementFunction,
            "position",
            object.position().get(),
            true,
            FUNCTION_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementFunction,
            "preconditions",
            object.preconditions().get(),
            false,
            false,
            FUNCTION_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementFunction,
            "inputs",
            object.inputs().get(),
            false,
            false,
            FUNCTION_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementFunction,
            "outputs",
            object.outputs().get(),
            false,
            false,
            FUNCTION_TOPIC,
        );
        self.document_list(
            qname,
            ObjectKind::RequirementFunction,
            "effects",
            object.effects().get(),
            false,
            false,
            FUNCTION_TOPIC,
        );
        match function_type {
            1 => {
                self.require_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "outputs",
                    object.outputs().get(),
                    "操作功能必须说明完成后向用户展示的输出",
                    FUNCTION_TOPIC,
                );
                self.require_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "effects",
                    object.effects().get(),
                    "操作功能必须说明导致的系统状态改变",
                    FUNCTION_TOPIC,
                );
            }
            2 => {
                self.forbid_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "inputs",
                    object.inputs().get(),
                    "动作由系统发起，不能有用户输入",
                    FUNCTION_TOPIC,
                );
                self.forbid_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "outputs",
                    object.outputs().get(),
                    "动作不直接向用户展示信息，不能有输出",
                    FUNCTION_TOPIC,
                );
                self.require_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "effects",
                    object.effects().get(),
                    "动作必须说明导致的系统状态改变",
                    FUNCTION_TOPIC,
                );
            }
            3 => {
                self.require_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "outputs",
                    object.outputs().get(),
                    "展示功能必须说明向用户显示的信息",
                    FUNCTION_TOPIC,
                );
                self.forbid_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "effects",
                    object.effects().get(),
                    "展示不会导致系统状态改变，不能有 effects",
                    FUNCTION_TOPIC,
                );
            }
            4 => {
                self.forbid_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "inputs",
                    object.inputs().get(),
                    "通知由系统发起，不能有用户输入",
                    FUNCTION_TOPIC,
                );
                self.require_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "outputs",
                    object.outputs().get(),
                    "通知功能必须说明向用户显示的信息",
                    FUNCTION_TOPIC,
                );
                self.forbid_document_list(
                    qname,
                    ObjectKind::RequirementFunction,
                    "effects",
                    object.effects().get(),
                    "通知不会导致系统状态改变，不能有 effects",
                    FUNCTION_TOPIC,
                );
            }
            _ => {}
        }
    }

    fn string(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        value: &str,
        required: bool,
        topic: &str,
    ) {
        if value.trim().is_empty() && required {
            self.missing(qname, kind, field, "String（非空）", topic);
        }
    }

    fn enum_value(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        value: u8,
        required: bool,
        allowed: &str,
        slug: Option<&str>,
        topic: &str,
    ) {
        if value == 0 {
            if required {
                self.missing(qname, kind, field, allowed, topic);
            }
            return;
        }
        if slug.is_none() {
            self.error(
                qname,
                kind,
                field,
                "invalid-value",
                format!("字段 `{field}` 的值不在允许范围内"),
                allowed,
                value.to_string(),
                topic,
            );
        }
    }

    fn parent(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        parent: crate::hash::SymbolHash,
        expected: ObjectKind,
        topic: &str,
    ) {
        self.reference(qname, kind, "parent", parent, expected, true, topic);
    }

    fn reference(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        symbol: crate::hash::SymbolHash,
        expected: ObjectKind,
        required: bool,
        topic: &str,
    ) -> Option<String> {
        if symbol.is_zero() {
            if required {
                self.missing(qname, kind, field, expected.name(), topic);
            }
            return None;
        }
        let target_qname = match self.repo.resolve(symbol) {
            Ok(target_qname) => target_qname,
            Err(_) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的对象不存在"),
                    expected.name(),
                    symbol.to_hex(),
                    topic,
                );
                return None;
            }
        };
        let target = match self.repo.find_by_qname(&target_qname) {
            Ok(target) => target,
            Err(_) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的对象不存在"),
                    expected.name(),
                    target_qname,
                    topic,
                );
                return None;
            }
        };
        let target = match self.repo.read(target) {
            Ok(target) => target,
            Err(error) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的对象无法读取：{error}"),
                    expected.name(),
                    target_qname,
                    topic,
                );
                return None;
            }
        };
        if target.kind() != expected {
            self.error(
                qname,
                kind,
                field,
                "wrong-type",
                format!("字段 `{field}` 引用的对象类型不正确"),
                expected.name(),
                format!("{}（{}）", target_qname, target.kind().name()),
                topic,
            );
            return None;
        }
        Some(target_qname)
    }

    fn symbol_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        refs: &[crate::hash::SymbolHash],
        required: bool,
        expected: ObjectKind,
        topic: &str,
    ) -> Option<Vec<String>> {
        if refs.is_empty() {
            if required {
                self.missing(
                    qname,
                    kind,
                    field,
                    &format!("{} qname 列表，至少 1 项", expected.name()),
                    topic,
                );
            }
            return None;
        }

        let mut result = Vec::new();
        let mut seen = BTreeSet::new();
        for symbol in refs {
            if let Some(target_qname) =
                self.reference(qname, kind, field, *symbol, expected, required, topic)
            {
                if !seen.insert(target_qname.clone()) {
                    self.error(
                        qname,
                        kind,
                        field,
                        "duplicate-reference",
                        format!("字段 `{field}` 重复引用同一个对象"),
                        expected.name(),
                        target_qname,
                        topic,
                    );
                } else {
                    result.push(target_qname);
                }
            }
        }
        Some(result)
    }

    fn document_text(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        hash: ObjectHash,
        required: bool,
        topic: &str,
    ) {
        if hash.is_zero() {
            if required {
                self.missing(qname, kind, field, "DocumentText（非空）", topic);
            }
            return;
        }
        let object = match self.repo.read(hash) {
            Ok(object) => object,
            Err(error) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的文档不存在：{error}"),
                    "DocumentText",
                    hash.to_hex(),
                    topic,
                );
                return;
            }
        };
        let actual = object.kind();
        let Object::DocumentText(text) = object else {
            self.wrong_kind(qname, kind, field, "DocumentText", actual, topic);
            return;
        };
        self.check_text(qname, kind, field, &text, topic);
    }

    fn check_text(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        text: &DocumentText,
        topic: &str,
    ) {
        if text.content().trim().is_empty() {
            self.empty(qname, kind, field, "非空段落", topic);
        } else if text.content().contains(['\n', '\r']) {
            self.error(
                qname,
                kind,
                field,
                "invalid-value",
                format!("字段 `{field}` 的文本必须是单个段落"),
                "不含换行的单段文本",
                "包含换行",
                topic,
            );
        }
    }

    fn document_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        hash: ObjectHash,
        field_required: bool,
        items_required: bool,
        topic: &str,
    ) {
        if hash.is_zero() {
            if field_required {
                self.missing(
                    qname,
                    kind,
                    field,
                    "DocumentList，元素为 DocumentText",
                    topic,
                );
            }
            return;
        }
        let object = match self.repo.read(hash) {
            Ok(object) => object,
            Err(error) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的文档不存在：{error}"),
                    "DocumentList",
                    hash.to_hex(),
                    topic,
                );
                return;
            }
        };
        let actual = object.kind();
        let Object::DocumentList(list) = object else {
            self.wrong_kind(qname, kind, field, "DocumentList", actual, topic);
            return;
        };
        self.check_document_list(qname, kind, field, &list, items_required, topic);
    }

    fn check_document_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        list: &DocumentList,
        items_required: bool,
        topic: &str,
    ) {
        let items = list.items();
        if items.is_empty() {
            if items_required {
                self.empty(qname, kind, field, "DocumentList，至少 1 项", topic);
            }
            return;
        }
        let mut valid = 0;
        for (index, item) in items.iter().enumerate() {
            let object = match self.repo.read(*item) {
                Ok(object) => object,
                Err(error) => {
                    self.item_error(
                        qname,
                        kind,
                        field,
                        index,
                        "missing-reference",
                        format!("第 {} 项不存在：{error}", index + 1),
                        "DocumentText",
                        item.to_hex(),
                        topic,
                    );
                    continue;
                }
            };
            let actual = object.kind();
            let Object::DocumentText(text) = object else {
                self.item_wrong_kind(qname, kind, field, index, "DocumentText", actual, topic);
                continue;
            };
            if text.content().trim().is_empty() {
                self.item_error(
                    qname,
                    kind,
                    field,
                    index,
                    "empty-item",
                    format!("第 {} 项为空", index + 1),
                    "非空 DocumentText",
                    "empty",
                    topic,
                );
                continue;
            }
            if text.content().contains(['\n', '\r']) {
                self.item_error(
                    qname,
                    kind,
                    field,
                    index,
                    "invalid-value",
                    format!("第 {} 项的文本必须是单个段落", index + 1),
                    "不含换行的单段文本",
                    "包含换行",
                    topic,
                );
                continue;
            }
            valid += 1;
        }
        if items_required && valid == 0 {
            self.empty(qname, kind, field, "DocumentList，至少 1 项非空", topic);
        }
    }

    fn paragraph_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        hash: ObjectHash,
        field_required: bool,
        items_required: bool,
        allowed: &[ObjectKind],
        topic: &str,
    ) {
        if hash.is_zero() {
            if field_required {
                self.missing(qname, kind, field, &paragraph_expectation(allowed), topic);
            }
            return;
        }
        let object = match self.repo.read(hash) {
            Ok(object) => object,
            Err(error) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的文档不存在：{error}"),
                    "DocumentParagraphList",
                    hash.to_hex(),
                    topic,
                );
                return;
            }
        };
        let actual = object.kind();
        let Object::DocumentParagraphList(list) = object else {
            self.wrong_kind(qname, kind, field, "DocumentParagraphList", actual, topic);
            return;
        };
        self.check_paragraph_list(qname, kind, field, &list, items_required, allowed, topic);
    }

    fn check_paragraph_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        list: &DocumentParagraphList,
        items_required: bool,
        allowed: &[ObjectKind],
        topic: &str,
    ) {
        let items = list.items();
        if items.is_empty() {
            if items_required {
                self.empty(qname, kind, field, &paragraph_expectation(allowed), topic);
            }
            return;
        }
        let mut valid = 0;
        for (index, item) in items.iter().enumerate() {
            let object = match self.repo.read(*item) {
                Ok(object) => object,
                Err(error) => {
                    self.item_error(
                        qname,
                        kind,
                        field,
                        index,
                        "missing-reference",
                        format!("第 {} 项不存在：{error}", index + 1),
                        &paragraph_expectation(allowed),
                        item.to_hex(),
                        topic,
                    );
                    continue;
                }
            };
            if !allowed.contains(&object.kind()) {
                self.item_wrong_kind(
                    qname,
                    kind,
                    field,
                    index,
                    &paragraph_expectation(allowed),
                    object.kind(),
                    topic,
                );
                continue;
            }
            match &object {
                Object::DocumentText(text) => {
                    if text.content().trim().is_empty() {
                        self.item_error(
                            qname,
                            kind,
                            field,
                            index,
                            "empty-item",
                            format!("第 {} 项为空", index + 1),
                            "非空 DocumentText",
                            "empty",
                            topic,
                        );
                        continue;
                    }
                    if text.content().contains(['\n', '\r']) {
                        self.item_error(
                            qname,
                            kind,
                            field,
                            index,
                            "invalid-value",
                            format!("第 {} 项的文本必须是单个段落", index + 1),
                            "不含换行的单段文本",
                            "包含换行",
                            topic,
                        );
                        continue;
                    }
                }
                Object::DocumentHtml(html) => {
                    if html.source().trim().is_empty() {
                        self.item_error(
                            qname,
                            kind,
                            field,
                            index,
                            "empty-item",
                            format!("第 {} 项为空", index + 1),
                            "非空 DocumentHtml",
                            "empty",
                            topic,
                        );
                        continue;
                    }
                }
                _ => {}
            }
            valid += 1;
        }
        if items_required && valid == 0 {
            self.empty(
                qname,
                kind,
                field,
                &format!("{}，至少 1 项非空", paragraph_expectation(allowed)),
                topic,
            );
        }
    }

    fn object_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        hash: ObjectHash,
        field_required: bool,
        items_required: bool,
        expected: ObjectKind,
        topic: &str,
    ) {
        if hash.is_zero() {
            if field_required {
                self.missing(
                    qname,
                    kind,
                    field,
                    &format!("ObjectList<{}>", expected.name()),
                    topic,
                );
            }
            return;
        }
        let object = match self.repo.read(hash) {
            Ok(object) => object,
            Err(error) => {
                self.error(
                    qname,
                    kind,
                    field,
                    "missing-reference",
                    format!("字段 `{field}` 引用的列表不存在：{error}"),
                    format!("ObjectList<{}>", expected.name()),
                    hash.to_hex(),
                    topic,
                );
                return;
            }
        };
        let actual = object.kind();
        let Object::ObjectList(list) = object else {
            self.wrong_kind(
                qname,
                kind,
                field,
                &format!("ObjectList<{}>", expected.name()),
                actual,
                topic,
            );
            return;
        };
        self.check_object_list(qname, kind, field, &list, items_required, expected, topic);
    }

    fn check_object_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        list: &ObjectList,
        items_required: bool,
        expected: ObjectKind,
        topic: &str,
    ) {
        let items = list.items();
        if items.is_empty() {
            if items_required {
                self.empty(
                    qname,
                    kind,
                    field,
                    &format!("ObjectList<{}>，至少 1 项", expected.name()),
                    topic,
                );
            }
            return;
        }
        let mut valid = 0;
        let mut seen = BTreeSet::new();
        for (index, item) in items.iter().enumerate() {
            let object = match self.repo.read(*item) {
                Ok(object) => object,
                Err(error) => {
                    self.item_error(
                        qname,
                        kind,
                        field,
                        index,
                        "missing-reference",
                        format!("第 {} 项不存在：{error}", index + 1),
                        expected.name(),
                        item.to_hex(),
                        topic,
                    );
                    continue;
                }
            };
            if object.kind() != expected {
                self.item_wrong_kind(
                    qname,
                    kind,
                    field,
                    index,
                    expected.name(),
                    object.kind(),
                    topic,
                );
                continue;
            }
            let item_qname = self
                .repo
                .resolve(object.qname())
                .unwrap_or_else(|_| item.to_hex());
            if !seen.insert(item_qname.clone()) {
                self.item_error(
                    qname,
                    kind,
                    field,
                    index,
                    "duplicate-reference",
                    format!("第 {} 项重复引用同一个对象", index + 1),
                    expected.name(),
                    item_qname,
                    topic,
                );
                continue;
            }
            valid += 1;
        }
        if items_required && valid == 0 {
            self.empty(
                qname,
                kind,
                field,
                &format!("ObjectList<{}>，至少 1 项", expected.name()),
                topic,
            );
        }
    }

    fn require_document_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        hash: ObjectHash,
        message: &str,
        topic: &str,
    ) {
        if hash.is_zero() {
            self.error(
                qname,
                kind,
                field,
                "missing-field",
                message,
                "DocumentList，至少 1 项",
                "未设置",
                topic,
            );
            return;
        }
        self.document_list(qname, kind, field, hash, false, true, topic);
    }

    fn forbid_document_list(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &'static str,
        hash: ObjectHash,
        message: &str,
        topic: &str,
    ) {
        if !hash.is_zero() {
            self.error(
                qname,
                kind,
                field,
                "field-not-allowed",
                message,
                "未设置",
                "已设置",
                topic,
            );
        }
    }

    fn missing(&mut self, qname: &str, kind: ObjectKind, field: &str, expected: &str, topic: &str) {
        self.error(
            qname,
            kind,
            field,
            "missing-field",
            format!("缺少必填字段 `{field}` 或该字段为空"),
            expected,
            "未设置",
            topic,
        );
    }

    fn empty(&mut self, qname: &str, kind: ObjectKind, field: &str, expected: &str, topic: &str) {
        self.error(
            qname,
            kind,
            field,
            "empty-field",
            format!("必填字段 `{field}` 不能为空"),
            expected,
            "空",
            topic,
        );
    }

    fn wrong_kind(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &str,
        expected: &str,
        actual: ObjectKind,
        topic: &str,
    ) {
        self.error(
            qname,
            kind,
            field,
            "wrong-type",
            format!("字段 `{field}` 的值类型不正确"),
            expected,
            actual.name(),
            topic,
        );
    }

    fn item_wrong_kind(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &str,
        index: usize,
        expected: &str,
        actual: ObjectKind,
        topic: &str,
    ) {
        self.item_error(
            qname,
            kind,
            field,
            index,
            "wrong-type",
            format!("第 {} 项的类型不正确", index + 1),
            expected,
            actual.name(),
            topic,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn item_error(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &str,
        index: usize,
        code: &'static str,
        message: String,
        expected: &str,
        actual: impl Into<String>,
        topic: &str,
    ) {
        self.error(
            qname,
            kind,
            &format!("{field}[{}]", index + 1),
            code,
            message,
            expected,
            actual,
            topic,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn error(
        &mut self,
        qname: &str,
        kind: ObjectKind,
        field: &str,
        code: &'static str,
        message: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
        topic: &str,
    ) {
        self.diagnostics.push(Diagnostic {
            qname: qname.to_owned(),
            kind: kind.name(),
            field: field.to_owned(),
            code,
            message: message.into(),
            expected: expected.into(),
            actual: actual.into(),
            help: format!("运行 `arche help {topic}`，按 `{field}` 字段的说明修正"),
        });
    }
}

fn paragraph_expectation(allowed: &[ObjectKind]) -> String {
    let names = allowed
        .iter()
        .map(|kind| kind.name())
        .collect::<Vec<_>>()
        .join(" 或 ");
    format!("DocumentParagraphList，元素为 {names}")
}

struct Diagnostic {
    qname: String,
    kind: &'static str,
    field: String,
    code: &'static str,
    message: String,
    expected: String,
    actual: String,
    help: String,
}

impl Diagnostic {
    fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("error[{}]: {}\n", self.code, self.message));
        out.push_str(&format!("  --> {} ({})\n", self.qname, self.kind));
        out.push_str("   |\n");
        out.push_str(&format!("   | field: {}\n", self.field));
        out.push_str(&format!("   | expected: {}\n", self.expected));
        out.push_str(&format!("   | actual: {}\n", self.actual));
        out.push_str("   |\n");
        out.push_str(&format!("   = help: {}\n", self.help));
        out
    }
}
