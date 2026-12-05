//! Compile and validate the workflow sources under `projects/foundry/workflows`.

use foundry_domain::task::definition::dsl::parse_workflow;
use foundry_domain::task::definition::validate::validate;
use std::path::PathBuf;

fn workflow_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows")
}

#[test]
fn every_workflow_source_compiles_and_validates() {
    let dir = workflow_dir();
    let mut sources = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "workflow")
        })
        .collect::<Vec<_>>();
    sources.sort();

    assert!(
        !sources.is_empty(),
        "no workflow sources in {}",
        dir.display()
    );

    for path in sources {
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let parsed =
            parse_workflow(&source).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert!(
            !parsed.id.is_empty(),
            "{} has no workflow id",
            path.display()
        );
        let validation = validate(&parsed.body, &|_| true);
        assert!(
            validation.is_valid(),
            "{}: {:?}",
            path.display(),
            validation.errors
        );
    }
}
