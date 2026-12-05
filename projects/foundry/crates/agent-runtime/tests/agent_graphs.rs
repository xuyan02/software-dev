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
fn review_graphs_compose_four_levels_with_two_scopes() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents");
    let mut levels = std::collections::HashSet::new();
    let mut scopes = std::collections::HashSet::new();

    for level in 1..=4 {
        for (path, scope) in [
            (
                root.join(format!("code_develop/reviewer_l{level}.graph")),
                "task",
            ),
            (
                root.join(format!("code_review_l{level}_full/reviewer.graph")),
                "full",
            ),
        ] {
            let source = std::fs::read_to_string(&path).expect("read review graph");
            let level_file = format!("../prompts/review_level_l{level}.md");
            let scope_file = format!("../prompts/review_scope_{scope}.md");
            assert!(source.contains(&level_file), "{}", path.display());
            assert!(source.contains(&scope_file), "{}", path.display());
            levels.insert(level_file);
            scopes.insert(scope_file);
        }
    }

    assert_eq!(levels.len(), 4);
    assert_eq!(scopes.len(), 2);
}

#[tokio::test]
async fn every_agent_graph_builds() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../agents");
    let mut paths = Vec::new();
    graph_files(&root, &mut paths);
    paths.sort();

    assert_eq!(paths.len(), 16, "every current-task role needs a graph");

    let builder = GraphBuilder::new(Arc::new(FileGraphRegistry::new()));

    for path in &paths {
        let graph = builder
            .build(path)
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));

        let expected_shell = path.ends_with("code_develop/task_developer.graph")
            || path.ends_with("development_iteration/inspector.graph");
        assert_eq!(
            graph.capsules().contains(&CapsuleKind::Shell),
            expected_shell,
            "{}",
            path.display()
        );
    }
}
