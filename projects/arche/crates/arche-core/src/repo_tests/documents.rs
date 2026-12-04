use super::*;

#[test]
fn requirement_story_v2_links_supporters_functions_and_protagonist() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (protagonist, _) = repo.create_requirement_user("protagonist", "主角").unwrap();
    let protagonist = repo.resolve(protagonist).unwrap();
    let (support, _) = repo.create_requirement_user("support", "辅助用户").unwrap();
    let support = repo.resolve(support).unwrap();
    repo.create_requirement_system("系统").unwrap();
    repo.create_requirement_module("requirement/system/系统", "模块")
        .unwrap();
    let (function, _) = repo
        .create_requirement_function("requirement/system/系统/模块", "功能")
        .unwrap();
    let function = repo.resolve(function).unwrap();
    let (story, _) = repo.create_requirement_story("旅程").unwrap();
    let story = repo.resolve(story).unwrap();

    repo.set_refs(&story, "supporters", &[support]).unwrap();
    repo.set_refs(&story, "protagonist", &[protagonist])
        .unwrap();
    repo.set_refs(&story, "functions", &[function]).unwrap();
    repo.import_doc_json(
        &story,
        r#"{"fields":{
            "narrative":{"type":"DocumentParagraphList","items":[
                {"type":"DocumentText","content":[{"type":"text","text":"主角打开列表，选择一项并完成操作。"}]},
                {"type":"DocumentText","content":[{"type":"text","text":"其他用户收到结果并确认。"}]}
            ]},
            "requirement":{"type":"DocumentList","items":[
                {"type":"text","text":"满足主角快速完成操作的需求。"}
            ]}
        }}"#,
    )
    .unwrap();

    let hash = repo.find_by_qname(&story).unwrap();
    let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
        panic!("not a story");
    };
    assert_eq!(story.supporters().len(), 1);
    assert!(!story.supporters().contains(&story.protagonist().get()));
    assert_eq!(story.functions().len(), 1);
    assert!(!story.protagonist().is_zero());
    assert!(story.narrative().get() != ObjectHash::ZERO);
    assert!(!story.requirement().is_empty());
}

#[test]
fn requirement_users_are_appended_to_the_root_user_list() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (user, hash) = repo
        .create_requirement_user("project-sponsor", "项目发起人")
        .unwrap();
    let qname = repo.resolve(user).unwrap();
    assert!(qname.starts_with("requirement/user/"), "{qname}");
    let root = repo.find_by_qname("requirement").unwrap();
    let root = repo.read(root).unwrap();
    let Object::RequirementRoot(root) = root else {
        panic!("requirement is not a root");
    };
    let list = repo.read(root.user).unwrap();
    let Object::ObjectList(list) = list else {
        panic!("requirement/user is not a list");
    };
    assert_eq!(list.items, vec![hash]);
    assert!(repo.find_by_qname(&qname).is_ok());

    repo.import_doc_json(
        &qname,
        r#"{"fields":{
            "display_name":"修改后的发起人",
            "priority":2,
            "needs":{"type":"DocumentList","items":[{"type":"text","text":"能够初始化平台"}]}
        }}"#,
    )
    .unwrap();
    repo.set_scalar(&qname, "occupation", "管理员").unwrap();
    let hash = repo.find_by_qname(&qname).unwrap();
    let Object::RequirementUser(user) = repo.read(hash).unwrap() else {
        panic!("not a user");
    };
    assert_eq!(user.display_name(), "修改后的发起人");
    assert_eq!(user.occupation(), "管理员");
    assert_eq!(user.priority(), 2);
    assert!(!user.needs().is_empty());
}

#[test]
fn requirement_hierarchy_is_explicit() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (system, _) = repo.create_requirement_system("仓库系统").unwrap();
    let (module, _) = repo
        .create_requirement_module("requirement/system/仓库系统", "订单管理")
        .unwrap();
    let (function, _) = repo
        .create_requirement_function("requirement/system/仓库系统/订单管理", "创建订单")
        .unwrap();
    assert_eq!(repo.resolve(system).unwrap(), "requirement/system/仓库系统");
    assert_eq!(
        repo.resolve(module).unwrap(),
        "requirement/system/仓库系统/订单管理"
    );
    assert_eq!(
        repo.resolve(function).unwrap(),
        "requirement/system/仓库系统/订单管理/创建订单"
    );
    assert!(
        repo.find_by_qname("requirement/system/仓库系统/订单管理")
            .is_ok()
    );
}

#[test]
fn document_fields_are_typed_and_authorable() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let system = "requirement/system/仓库系统";
    let module = "requirement/system/仓库系统/订单管理";
    repo.create_requirement_system("仓库系统").unwrap();
    repo.create_requirement_module(system, "订单管理").unwrap();
    repo.create_requirement_function(module, "创建订单")
        .unwrap();
    let story = "requirement/story/order-story";
    repo.create_requirement_story("order-story").unwrap();

    repo.doc_list_add(story, "requirement").unwrap();
    repo.doc_list_item_add(story, "requirement", "满足创建订单的需求")
        .unwrap();

    let hash = repo.find_by_qname(story).unwrap();
    let Object::RequirementStory(story) = repo.read(hash).unwrap() else {
        panic!("not a story");
    };
    assert_eq!(story.requirement(), ["满足创建订单的需求"]);
}

#[test]
fn action_functions_reject_inputs_and_outputs() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let system = "requirement/system/仓库系统";
    let module = "requirement/system/仓库系统/订单管理";
    let function = "requirement/system/仓库系统/订单管理/关闭订单";
    repo.create_requirement_system("仓库系统").unwrap();
    repo.create_requirement_module(system, "订单管理").unwrap();
    repo.create_requirement_function(module, "关闭订单")
        .unwrap();
    repo.set_scalar(function, "type", "2").unwrap();
    repo.doc_list_item_add(function, "inputs", "关闭原因")
        .unwrap();
    repo.doc_list_item_add(function, "outputs", "关闭结果")
        .unwrap();
    let errors = repo.check().unwrap();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("must not have inputs")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("must not have outputs")),
        "{errors:?}"
    );
}

#[test]
fn display_and_notification_functions_reject_effects() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let system = "requirement/system/仓库系统";
    let module = "requirement/system/仓库系统/订单管理";
    let display_function = "requirement/system/仓库系统/订单管理/查看订单";
    let notification_function = "requirement/system/仓库系统/订单管理/订单通知";
    repo.create_requirement_system("仓库系统").unwrap();
    repo.create_requirement_module(system, "订单管理").unwrap();
    repo.create_requirement_function(module, "查看订单")
        .unwrap();
    repo.create_requirement_function(module, "订单通知")
        .unwrap();
    repo.set_scalar(display_function, "type", "3").unwrap();
    repo.set_scalar(notification_function, "type", "4").unwrap();
    repo.doc_list_item_add(display_function, "effects", "订单状态变为关闭")
        .unwrap();
    repo.doc_list_item_add(notification_function, "effects", "订单状态变为关闭")
        .unwrap();
    let errors = repo.check().unwrap();
    assert_eq!(
        errors
            .iter()
            .filter(|error| error.contains("must not have effects"))
            .count(),
        2,
        "{errors:?}"
    );
}

#[test]
fn place_child_inserts_before_the_anchor() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (system, _) = repo.create_requirement_system("platform").unwrap();
    let system_qname = repo.resolve(system).unwrap();
    let (a, _) = repo.create_requirement_module(&system_qname, "a").unwrap();
    let (_b, _) = repo.create_requirement_module(&system_qname, "b").unwrap();
    let (c, _) = repo.create_requirement_module(&system_qname, "c").unwrap();
    let a_qname = repo.resolve(a).unwrap();
    let c_qname = repo.resolve(c).unwrap();

    repo.place_child(&system_qname, &c_qname, &a_qname).unwrap();

    let (_, object) = repo.show_qname(&system_qname).unwrap();
    let PropertyValue::ObjectRef(list_hash) = object.get_property("modules").unwrap() else {
        panic!("modules is not a list");
    };
    let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
        panic!("modules is not an object list");
    };
    let names = list
        .items
        .iter()
        .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![c_qname.clone(), a_qname, format!("{system_qname}/b")]
    );

    // The field qname is the virtual tail anchor.
    repo.place_child(&system_qname, &c_qname, &format!("{system_qname}/modules"))
        .unwrap();
    let (_, object) = repo.show_qname(&system_qname).unwrap();
    let PropertyValue::ObjectRef(list_hash) = object.get_property("modules").unwrap() else {
        panic!("modules is not a list");
    };
    let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
        panic!("modules is not an object list");
    };
    assert_eq!(
        repo.resolve(repo.read(*list.items.last().unwrap()).unwrap().qname())
            .unwrap(),
        c_qname
    );
}

#[test]
fn place_child_orders_interaction_top_level() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let (requirement, _) = repo.create_requirement_system("platform").unwrap();
    let requirement_qname = repo.resolve(requirement).unwrap();
    let (system, _) = repo
        .create_interaction_system("platform", &requirement_qname, 1)
        .unwrap();
    let system_qname = repo.resolve(system).unwrap();
    let (a, _) = repo
        .create_interaction_page(&system_qname, "a", "A")
        .unwrap();
    let (_b, _) = repo
        .create_interaction_page(&system_qname, "b", "B")
        .unwrap();
    let (c, _) = repo
        .create_interaction_page(&system_qname, "c", "C")
        .unwrap();
    let a_qname = repo.resolve(a).unwrap();
    let c_qname = repo.resolve(c).unwrap();

    repo.place_child(&system_qname, &c_qname, &a_qname).unwrap();

    let (_, object) = repo.show_qname(&system_qname).unwrap();
    let PropertyValue::ObjectRefList(values) = object.get_property("top_level").unwrap() else {
        panic!("top_level is not a list");
    };
    let names = values
        .as_slice()
        .iter()
        .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![c_qname.clone(), a_qname, format!("{system_qname}/page/b")]
    );
}

#[test]
fn commits_the_missing_interaction_skeleton_to_main() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let skeleton_root = repo.head_commit().unwrap();
    let head = repo.read_commit(skeleton_root).unwrap();

    // Rewind main to a commit that predates the interaction space.
    let root_qname = repo.intern("root").unwrap();
    let interaction_qname = repo.intern("interaction").unwrap();
    let system_qname = repo.intern("interaction/system").unwrap();
    let flow_qname = repo.intern("interaction/flow").unwrap();
    let old_root_hash = head
        .objects
        .iter()
        .find(|(qname, _)| *qname == root_qname)
        .map(|(_, hash)| *hash)
        .unwrap();
    let Object::Root(mut old_root) = repo.read(old_root_hash).unwrap() else {
        panic!("root object");
    };
    old_root.interaction = ObjectHash::ZERO;
    let old_root_hash = repo.save_object(&Object::Root(old_root)).unwrap();
    let objects = head
        .objects
        .iter()
        .copied()
        .filter(|(qname, _)| {
            *qname != interaction_qname
                && *qname != system_qname
                && *qname != flow_qname
                && *qname != root_qname
        })
        .collect::<Vec<_>>();
    let mut snapshot = Snapshot::from_entries(objects);
    snapshot.insert(root_qname, old_root_hash);
    let old_main = repo
        .commit(
            Some(skeleton_root),
            old_root_hash,
            "pre interaction".to_owned(),
            "test",
            &snapshot,
        )
        .unwrap();

    let new_main = repo
        .ensure_interaction_skeleton_commit("main", "foundry")
        .unwrap()
        .expect("skeleton commit");
    assert!(repo.is_ancestor(old_main, new_main).unwrap());
    let commit = repo.read_commit(new_main).unwrap();
    assert!(
        commit
            .objects
            .iter()
            .any(|(qname, _)| *qname == interaction_qname)
    );
    assert!(
        commit
            .objects
            .iter()
            .any(|(qname, _)| *qname == system_qname)
    );
    assert!(commit.objects.iter().any(|(qname, _)| *qname == flow_qname));
    let root_hash = commit
        .objects
        .iter()
        .find(|(qname, _)| *qname == root_qname)
        .map(|(_, hash)| *hash)
        .unwrap();
    let Object::Root(root) = repo.read(root_hash).unwrap() else {
        panic!("root object");
    };
    assert!(!root.interaction.is_zero());

    // Running it again is a no-op.
    assert!(
        repo.ensure_interaction_skeleton_commit("main", "foundry")
            .unwrap()
            .is_none()
    );
}
