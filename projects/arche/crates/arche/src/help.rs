use anyhow::{Result, bail};

// Help topics are authored as standalone Markdown files under
// `projects/arche/help/` and embedded into the binary at compile time.
const OVERVIEW: &str = include_str!("../../../help/overview.md");
const OBJECTS: &str = include_str!("../../../help/objects.md");
const FIELDS: &str = include_str!("../../../help/fields.md");
const DESIGN: &str = include_str!("../../../help/design.md");
const WRITING: &str = include_str!("../../../help/writing.md");
const WRITING_DETAIL: &str = include_str!("../../../help/writing-detail.md");
const KINDS: &str = include_str!("../../../help/kinds.md");
const NAMING: &str = include_str!("../../../help/naming.md");
const TECHNICAL: &str = include_str!("../../../help/technical.md");
const REQUIREMENT: &str = include_str!("../../../help/requirement.md");
const REQUIREMENT_USER: &str = include_str!("../../../help/requirement-user.md");
const REQUIREMENT_STORY: &str = include_str!("../../../help/requirement-story.md");
const REQUIREMENT_SYSTEM: &str = include_str!("../../../help/requirement-system.md");
const REQUIREMENT_MODULE: &str = include_str!("../../../help/requirement-module.md");
const REQUIREMENT_FUNCTION: &str = include_str!("../../../help/requirement-function.md");
const INTERACTION: &str = include_str!("../../../help/interaction.md");
const INTERACTION_SYSTEM: &str = include_str!("../../../help/interaction-system.md");
const INTERACTION_FLOW: &str = include_str!("../../../help/interaction-flow.md");
const CONCEPT: &str = include_str!("../../../help/concept.md");
const STAGING: &str = include_str!("../../../help/staging.md");
const SOURCE: &str = include_str!("../../../help/source.md");
const REMOTE: &str = include_str!("../../../help/remote.md");
const EXAMPLES: &str = include_str!("../../../help/examples.md");

/// The kinds `arche help <kind>` answers for, and the topics [`design_kind`] maps to a
/// section of `design.md`. Sections of that file are found by their heading (see
/// [`print_design_section`]), not by this list.
///
/// [`design_kind`] compares its argument with these names lowercased *and with the
/// hyphens removed*: the topic that reaches `design.md` is `requirementsystem` or
/// `technicalclass`, not the kebab-case `requirement-system` / `technical-class` that
/// the rest of the CLI uses. The kebab-case spelling answers its own page instead
/// (`arche help requirement-system` prints `requirement-system.md`), so the same kind
/// has two entrances with no overlap. Add a kind here, in PascalCase, when it gains a
/// section in `design.md`.
const DESIGN_KINDS: &[&str] = &[
    "TechnicalSystem",
    "TechnicalModule",
    "TechnicalLayer",
    "TechnicalDirectory",
    "TechnicalFile",
    "TechnicalNamespace",
    "TechnicalClass",
    "TechnicalStruct",
    "TechnicalEnum",
    "TechnicalInterface",
    "TechnicalMixin",
    "TechnicalMethod",
    "TechnicalFunction",
    "TechnicalPart",
    "TechnicalVariable",
    "TechnicalConstant",
    "TechnicalMember",
    "TechnicalProperty",
    "TechnicalEnumValue",
    "TechnicalArgument",
    "TechnicalReturnValue",
    "RequirementUser",
    "RequirementStory",
    "RequirementSystem",
    "RequirementModule",
    "RequirementFunction",
];

fn interaction_type_help(topic: &str) -> Option<&'static str> {
    Some(match topic {
        "interaction-page" => include_str!("../../../help/interaction-page.md"),
        "interaction-panel" => include_str!("../../../help/interaction-panel.md"),
        "interaction-dialog" => include_str!("../../../help/interaction-dialog.md"),
        "interaction-menu" => include_str!("../../../help/interaction-menu.md"),
        "interaction-notification" => include_str!("../../../help/interaction-notification.md"),
        "interaction-tooltip" => include_str!("../../../help/interaction-tooltip.md"),
        "interaction-button" => include_str!("../../../help/interaction-button.md"),
        "interaction-link" => include_str!("../../../help/interaction-link.md"),
        "interaction-text" => include_str!("../../../help/interaction-text.md"),
        "interaction-image" => include_str!("../../../help/interaction-image.md"),
        "interaction-badge" => include_str!("../../../help/interaction-badge.md"),
        "interaction-avatar" => include_str!("../../../help/interaction-avatar.md"),
        "interaction-progress" => include_str!("../../../help/interaction-progress.md"),
        "interaction-chart" => include_str!("../../../help/interaction-chart.md"),
        "interaction-divider" => include_str!("../../../help/interaction-divider.md"),
        "interaction-text-input" => include_str!("../../../help/interaction-text-input.md"),
        "interaction-number-input" => include_str!("../../../help/interaction-number-input.md"),
        "interaction-password-input" => {
            include_str!("../../../help/interaction-password-input.md")
        }
        "interaction-textarea" => include_str!("../../../help/interaction-textarea.md"),
        "interaction-select" => include_str!("../../../help/interaction-select.md"),
        "interaction-combobox" => include_str!("../../../help/interaction-combobox.md"),
        "interaction-checkbox" => include_str!("../../../help/interaction-checkbox.md"),
        "interaction-radio-group" => include_str!("../../../help/interaction-radio-group.md"),
        "interaction-switch" => include_str!("../../../help/interaction-switch.md"),
        "interaction-date-picker" => include_str!("../../../help/interaction-date-picker.md"),
        "interaction-date-range-picker" => {
            include_str!("../../../help/interaction-date-range-picker.md")
        }
        "interaction-time-picker" => include_str!("../../../help/interaction-time-picker.md"),
        "interaction-slider" => include_str!("../../../help/interaction-slider.md"),
        "interaction-file-upload" => include_str!("../../../help/interaction-file-upload.md"),
        "interaction-rich-text-editor" => {
            include_str!("../../../help/interaction-rich-text-editor.md")
        }
        "interaction-code-editor" => include_str!("../../../help/interaction-code-editor.md"),
        "interaction-table" => include_str!("../../../help/interaction-table.md"),
        "interaction-list" => include_str!("../../../help/interaction-list.md"),
        "interaction-tree" => include_str!("../../../help/interaction-tree.md"),
        "interaction-pagination" => include_str!("../../../help/interaction-pagination.md"),
        "interaction-command" => include_str!("../../../help/interaction-command.md"),
        "interaction-mode" => include_str!("../../../help/interaction-mode.md"),
        _ => return None,
    })
}

fn print_interaction_type(topic: &str) {
    if let Some(text) = interaction_type_help(topic) {
        print!("{text}");
    }
}

fn design_kind(topic: &str) -> Option<&'static str> {
    DESIGN_KINDS
        .iter()
        .copied()
        .find(|kind| kind.to_ascii_lowercase() == topic)
}

/// Print one kind's section of `design.md`.
///
/// A section starts at a line that names the kind and ends at the next line that starts a
/// section - a line at the left margin - not at the next *known* kind line. Those two
/// judgements used to be `line == kind` and `DESIGN_KINDS.contains(&line)`, and `design.md`
/// has a heading that names three kinds at once
/// (`RequirementSystem / RequirementModule / RequirementFunction`): it matches none of the
/// three, so `arche help requirementsystem` printed nothing and answered zero, and it is not
/// a member of `DESIGN_KINDS` either, so `RequirementStory` ran past the end of its own
/// section and printed the rest of the file.
///
/// A topic that has no section is an error rather than an empty answer: the caller asked for
/// documentation and could not tell "there is none" from "this build reads it wrong".
fn print_design_section(kind: &str) -> Result<()> {
    let mut printing = false;
    let mut found = false;
    for line in DESIGN.lines() {
        let heading = !line.trim().is_empty() && !line.starts_with([' ', '\t']);
        if !printing {
            if heading && line.split(" / ").any(|name| name.trim() == kind) {
                printing = true;
                found = true;
                println!("{line}");
            }
            continue;
        }
        if heading {
            break;
        }
        println!("{line}");
    }
    if !found {
        bail!("arche help has no design section for {kind}");
    }
    Ok(())
}

pub fn print(topic: Option<&str>) -> Result<()> {
    let topic = topic.map(|topic| topic.to_ascii_lowercase());
    // `design_kind` allocates while it lowers every name, so the lookup is made once
    // here rather than twice in the match below. A kind topic is not one of the explicit
    // arms (those are kebab-case), so answering it first keeps the output identical.
    if let Some(kind) = topic.as_deref().and_then(design_kind) {
        return print_design_section(kind);
    }
    match topic.as_deref() {
        None | Some("overview") => print!("{OVERVIEW}"),
        Some("objects") => print!("{OBJECTS}"),
        Some("fields") => print!("{FIELDS}"),
        Some("design") | Some("definitions") => print!("{DESIGN}"),
        Some("writing") | Some("document-writing") => print!("{WRITING}"),
        Some("writing-detail") | Some("writing-guide") => print!("{WRITING_DETAIL}"),
        Some("kinds") | Some("kind") => print!("{KINDS}"),
        Some("naming") | Some("names") => print!("{NAMING}"),
        Some("technical") => print!("{TECHNICAL}"),
        Some("requirement") | Some("requirements") => print!("{REQUIREMENT}"),
        Some("requirement-story") => print!("{REQUIREMENT_STORY}"),
        Some("requirement-user") => print!("{REQUIREMENT_USER}"),
        Some("requirement-system") => print!("{REQUIREMENT_SYSTEM}"),
        Some("requirement-module") => print!("{REQUIREMENT_MODULE}"),
        Some("requirement-function") => print!("{REQUIREMENT_FUNCTION}"),
        Some("interaction") | Some("interactions") => print!("{INTERACTION}"),
        Some("interaction-system") => print!("{INTERACTION_SYSTEM}"),
        Some("interaction-flow") | Some("interaction-flow-directory") => {
            print!("{INTERACTION_FLOW}")
        }
        Some(topic) if interaction_type_help(topic).is_some() => print_interaction_type(topic),
        Some(topic) if topic.starts_with("interaction-system") => print!("{INTERACTION_SYSTEM}"),
        Some(topic) if topic.starts_with("interaction-flow") => print!("{INTERACTION_FLOW}"),
        Some(topic) if topic.starts_with("interaction") => {
            bail!("unknown help topic {topic}")
        }
        Some("concept") | Some("concepts") => print!("{CONCEPT}"),
        Some("staging") | Some("index") => print!("{STAGING}"),
        Some("source") => print!("{SOURCE}"),
        Some("remote") => print!("{REMOTE}"),
        Some("examples") => print!("{EXAMPLES}"),
        // The two prefix arms above this line are deliberate aliases, not a rule that
        // prefixes are answered: `interaction-system*` and `interaction-flow*` answer the
        // system/flow documents so a reader whose spelling carries an extra suffix still
        // lands somewhere. Every other spelling starting with `interaction` is refused
        // by the arm above this comment. A topic that names no document at all is an
        // unknown topic, whichever prefix it shares with one: answering with another
        // topic's document tells the reader that a misspelt name exists.
        // `arche help technical-modul` used to print the field table and answer 0, so a
        // reader could not tell "there is no such topic" from "this is the topic, and it
        // is the field table".
        Some(other) => bail!("unknown help topic {other}"),
    }
    Ok(())
}
