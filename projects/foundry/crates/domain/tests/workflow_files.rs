//! Every workflow file must parse and validate.

use std::path::PathBuf;

#[test]
fn workflow_files_load() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let count = foundry_domain::task::definition::files::load_directory(&directory)
        .expect("workflow files parse");
    assert!(count >= 9, "loaded {count} workflows");
}
