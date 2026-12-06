use graph_lang::def::CapsuleKind;
use graph_lang::loader::{FileGraphRegistry, GraphBuilder};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How many graph files `agents/` ships: one per role in the current workflow
/// set. Adding or retiring a role changes this number on purpose; the failure
/// message names the directory so the count is traceable.
const CURRENT_AGENT_GRAPHS: usize = 43;

fn graph_files(root: &Path, paths: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(root).expect("read agents directory") {
        let path = entry.expect("directory entry").path();

        if path.is_dir() {
            graph_files(&path, paths);
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("graph") {
            paths.push(path);
        }
    }
}

#[test]
fn full_review_graphs_use_four_level_prompts() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents");
    let mut levels = std::collections::HashSet::new();

    for level in 1..=4 {
        let path = root.join(format!("code_review_l{level}_full/reviewer.graph"));
        let source = std::fs::read_to_string(&path).expect("read full review graph");
        let level_file = format!("../prompts/review_level_l{level}.md");
        assert!(source.contains(&level_file), "{}", path.display());
        assert!(
            source.contains("../prompts/review_scope_full.md"),
            "{}",
            path.display()
        );
        levels.insert(level_file);
    }

    assert_eq!(levels.len(), 4);

    // The development task has one reviewer with no fixed level or direction.
    let reviewer =
        std::fs::read_to_string(root.join("code_develop/reviewer.graph")).expect("read reviewer");
    assert!(reviewer.contains("../prompts/code_task_reviewer.md"));
    assert!(!reviewer.contains("review_level_l"));
}

#[tokio::test]
async fn every_agent_graph_builds() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents");
    let mut paths = Vec::new();
    graph_files(&root, &mut paths);
    paths.sort();

    assert_eq!(
        paths.len(),
        CURRENT_AGENT_GRAPHS,
        "agents/ must contain one graph per current workflow role"
    );

    // The roles whose shipped instructions call `shell`/`read_image` declare
    // `capsule shell`; the agentd test
    // `roles_whose_instructions_need_a_shell_declare_capsule_shell` pins the
    // other direction (an instruction that needs a shell must not lose the
    // declaration).
    let shell_graphs: &[&str] = &[
        "code_develop/task_developer.graph",
        "code_develop/resolver.graph",
        "development_iteration/inspector.graph",
        "requirement_design/designer.graph",
        "requirement_design/l2_reviewer.graph",
        "requirement_design/l3_reviewer.graph",
        "requirement_design/l4_reviewer.graph",
        "requirement_design/l5_reviewer.graph",
        "interaction_design/designer.graph",
        "interaction_design/l2_reviewer.graph",
        "interaction_design/l3_reviewer.graph",
        "interaction_design/l4_reviewer.graph",
        "interaction_design/l5_reviewer.graph",
        "visual_design/designer.graph",
        "visual_design/l2_reviewer.graph",
        "visual_design/l3_reviewer.graph",
        "visual_design/l4_reviewer.graph",
        "visual_design/l5_reviewer.graph",
        "architecture_design/designer.graph",
        "architecture_design/l2_reviewer.graph",
        "architecture_design/l3_reviewer.graph",
        "architecture_design/l4_reviewer.graph",
        "architecture_design/l5_reviewer.graph",
        "detailed_design/designer.graph",
        "detailed_design/l2_reviewer.graph",
        "detailed_design/l3_reviewer.graph",
        "detailed_design/l4_reviewer.graph",
        "detailed_design/l5_reviewer.graph",
        "integration_test/test_l2.graph",
        "integration_test/test_l3.graph",
        "integration_test/test_l4.graph",
        "integration_test/test_l5.graph",
        "integration_test/finalizer.graph",
    ];

    let builder = GraphBuilder::new(Arc::new(FileGraphRegistry::new()));

    for path in &paths {
        let graph = builder
            .build(path)
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));

        let relative = path.strip_prefix(&root).unwrap_or(path).to_string_lossy();
        let expected_shell = shell_graphs.contains(&relative.as_ref());
        assert_eq!(
            graph.capsules().contains(&CapsuleKind::Shell),
            expected_shell,
            "{}",
            path.display()
        );
    }
}
