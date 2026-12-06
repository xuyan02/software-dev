use super::*;

#[test]
fn comments_are_stored_outside_object_graph() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.set_document_text("technical/app", "position", "定位")
        .unwrap();
    repo.add_all().unwrap();
    repo.commit_index("add app", false).unwrap();
    let before = repo.find_by_qname("technical/app").unwrap();
    let comment = repo.comment_add("technical/app", "补充错误码").unwrap();
    assert_eq!(comment.id, 1);
    assert_eq!(comment.target, "technical/app");
    assert_eq!(repo.find_by_qname("technical/app").unwrap(), before);
    let comments = repo
        .comment_list(Some("technical/app"), CommentFilter::default())
        .unwrap();
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "补充错误码");
    repo.comment_resolve(comment.id, "已补充错误码", "reviewer-agent")
        .unwrap();
    let comments = repo.comment_list(None, CommentFilter::default()).unwrap();
    assert!(comments[0].resolved);
    assert_eq!(comments[0].conclusion, "已补充错误码");
    assert_eq!(comments[0].resolved_by, "reviewer-agent");
}

#[test]
fn comments_can_be_listed_for_a_subtree() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_namespace("technical", "ns").unwrap();
    repo.create_technical_class(None, Some("technical/namespace/ns"), "Foo")
        .unwrap();
    repo.add_all().unwrap();
    repo.commit_index("add ns", false).unwrap();
    repo.comment_add("technical/namespace/ns", "命名空间评论")
        .unwrap();
    let class = repo
        .comment_add("technical/namespace/ns/Foo", "类型评论")
        .unwrap();

    assert_eq!(
        repo.comment_list(Some("technical/namespace/ns"), CommentFilter::default())
            .unwrap()
            .len(),
        1
    );
    let subtree = repo
        .comment_list_subtree("technical/namespace/ns", CommentFilter::default())
        .unwrap();
    assert_eq!(subtree.len(), 2);
    assert!(
        subtree
            .iter()
            .any(|comment| comment.target == "technical/namespace/ns/Foo")
    );

    repo.comment_resolve(class.id, "已处理", "reviewer")
        .unwrap();
    assert_eq!(
        repo.comment_list_subtree(
            "technical/namespace/ns",
            CommentFilter {
                open_only: true,
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn comments_are_branch_scoped_and_merge_across_workspaces() {
    let source_temp = TempDir::new().unwrap();
    let source = Repository::init(source_temp.path()).unwrap();
    source.create_technical_system("app").unwrap();
    source.add_all().unwrap();
    source.commit_index("add app", false).unwrap();
    source.comment_add("technical/app", "主分支评论").unwrap();
    source.branch_create("feature").unwrap();
    source.checkout("feature", false).unwrap();
    source.comment_add("technical/app", "功能分支评论").unwrap();
    assert_eq!(
        source
            .comment_list(None, CommentFilter::default())
            .unwrap()
            .len(),
        1,
        "comment list must be scoped to the current branch"
    );
    assert_eq!(
        source
            .comment_list_on("main", None, CommentFilter::default())
            .unwrap()
            .len(),
        1
    );
    let exported = source.export_comments().unwrap();

    let target_temp = TempDir::new().unwrap();
    let target = Repository::init(target_temp.path()).unwrap();
    target.create_technical_system("app").unwrap();
    target.add_all().unwrap();
    target.commit_index("add app", false).unwrap();
    target.comment_add("technical/app", "本地评论").unwrap();
    target.import_comments(&exported, false).unwrap();

    let main = target
        .comment_list_on("main", None, CommentFilter::default())
        .unwrap();
    assert_eq!(main.len(), 2);
    assert_ne!(main[0].id, main[1].id);
    assert_eq!(
        target
            .comment_list_on("feature", None, CommentFilter::default())
            .unwrap()[0]
            .body,
        "功能分支评论"
    );
}

/// A comment id is global to the table, and the listings and `comment_clear` judge a comment
/// by the branch it is recorded under. `resolve` and `restore` take an id, so without the same
/// judgement a workspace could change a comment of another branch that it cannot even list -
/// and the conclusion and `updated_by` it wrote would travel to every copy through the merge.
#[test]
fn a_comment_of_another_branch_cannot_be_resolved_or_restored() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.add_all().unwrap();
    repo.commit_index("add app", false).unwrap();
    let main_comment = repo.comment_add("technical/app", "主分支评论").unwrap();
    repo.branch_create("feature").unwrap();
    repo.checkout("feature", false).unwrap();

    let error = repo
        .comment_resolve(main_comment.id, "已处理", "agent")
        .expect_err("a comment of another branch was resolved");
    assert!(
        format!("{error:#}").contains("is not on branch feature"),
        "{error:#}"
    );
    let error = repo
        .comment_restore(main_comment.id, "agent")
        .expect_err("a comment of another branch was restored");
    assert!(
        format!("{error:#}").contains("is not on branch feature"),
        "{error:#}"
    );

    let main = repo
        .comment_list_on("main", None, CommentFilter::default())
        .unwrap();
    assert_eq!(main.len(), 1);
    assert!(!main[0].resolved, "the refused resolve changed the record");
    assert!(!main[0].deleted, "the refused restore changed the record");

    // A comment of this branch is changed as before.
    let feature = repo.comment_add("technical/app", "功能分支评论").unwrap();
    let resolved = repo.comment_resolve(feature.id, "已处理", "agent").unwrap();
    assert!(resolved.resolved);
}

#[test]
fn concepts_can_share_a_name_across_dimensions() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.concept_create("concept/domain/agent", "智能体", "现实中的智能机器")
        .unwrap();
    repo.concept_create(
        "concept/requirement/agent",
        "智能体",
        "用户感知到的智能虚拟对象",
    )
    .unwrap();
    repo.concept_create("concept/technical/agent", "智能体", "程序中的内存对象")
        .unwrap();
    let concept = repo.concept_list().unwrap();
    assert_eq!(concept.len(), 3);
    let names = concept
        .iter()
        .map(|(_, concept)| concept.display_name.clone())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["智能体", "智能体", "智能体"]);
    assert!(repo.check().unwrap().is_empty());
}
