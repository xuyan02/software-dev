use graph_lang::def::CapsuleKind;
use graph_lang::loader::{FileGraphRegistry, GraphBuilder};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

    assert_eq!(paths.len(), 13, "every current-task role needs a graph");

    let builder = GraphBuilder::new(Arc::new(FileGraphRegistry::new()));

    for path in &paths {
        let graph = builder
            .build(path)
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));

        let expected_shell = path.ends_with("code_develop/task_developer.graph")
            || path.ends_with("code_develop/resolver.graph")
            || path.ends_with("development_iteration/inspector.graph");
        assert_eq!(
            graph.capsules().contains(&CapsuleKind::Shell),
            expected_shell,
            "{}",
            path.display()
        );
    }
}
