use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

#[test]
fn repo_flag_selects_the_repository_without_changing_directory() {
    let repo = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let init = arche().arg("init").arg(repo.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let repo_path = repo.path().to_str().unwrap();
    let created = arche()
        .current_dir(elsewhere.path())
        .args(["--repo", repo_path, "branch", "create", "feature"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");

    let listed = arche()
        .current_dir(elsewhere.path())
        .args(["-C", repo_path, "branch", "list"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{listed:?}");
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("feature"),
        "{listed:?}"
    );
}

#[test]
fn creates_technical_code_objects() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&["create", "technical-system", "--name", "app"]);
    run(&[
        "create",
        "technical-namespace",
        "--parent",
        "technical",
        "--name",
        "ns",
    ]);
    let class = run(&[
        "create",
        "technical-class",
        "--namespace",
        "technical/namespace/ns",
        "--name",
        "Foo",
    ]);
    assert!(class.contains("technical/namespace/ns/Foo"));
    let method = run(&[
        "create",
        "technical-method",
        "--parent",
        "technical/namespace/ns/Foo",
        "--prototype",
        "run()",
    ]);
    assert!(method.contains("run()"));
    run(&[
        "create",
        "technical-part",
        "--name",
        "body",
        "--parent",
        "technical/namespace/ns/Foo",
        "--source",
        "src/lib.rs:1-2",
    ]);
    run(&[
        "create",
        "technical-function",
        "--namespace",
        "technical/namespace/ns",
        "--name",
        "free",
    ]);

    let listed = run(&["ls"]);
    for kind in [
        "TechnicalClass",
        "TechnicalMethod",
        "TechnicalPart",
        "TechnicalFunction",
    ] {
        assert!(listed.contains(kind), "{kind} missing: {listed}");
    }

    let method_qname = method.lines().next().unwrap();
    let shown = run(&["show", method_qname]);
    assert!(shown.contains("arguments:"));
    assert!(shown.contains("return_value:"));
}

#[test]
fn imports_documents_and_applies_batch() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| arche_in(temp.path(), args);
    run(&["create", "technical-system", "--name", "app"]);

    let document = temp.path().join("position.json");
    std::fs::write(
        &document,
        r#"{"fields":{"position":{"type":"DocumentText","content":[{"type":"text","text":"应用入口"}]}}}"#,
    )
    .unwrap();
    run(&[
        "update",
        "technical/app",
        "--json",
        document.to_str().unwrap(),
    ]);
    let shown = run(&["show", "technical/app", "--format", "json"]);
    assert!(shown.contains("应用入口"), "{shown}");
    let searched = run(&["search", "--text", "应用入口"]);
    assert!(searched.contains("technical/app"), "{searched}");

    let plan = temp.path().join("plan.json");
    std::fs::write(
        &plan,
        r#"{
          "objects":[{"kind":"technical-module","name":"core","parent":"technical/app"}],
          "documents":[{"qname":"technical/app/core","fields":{"position":{"type":"DocumentText","content":[{"type":"text","text":"核心模块"}]}}}]
        }"#,
    )
    .unwrap();
    run(&["batch", "--json", plan.to_str().unwrap()]);
    let module = run(&["show", "technical/app/core"]);
    assert!(module.contains("核心模块"), "{module}");

    let tree = run(&[
        "show",
        "technical",
        "--format",
        "md",
        "--recursive",
        "--with-qname",
    ]);
    assert!(tree.contains("# technical\n"), "{tree}");
    assert!(tree.contains("# app\n"), "{tree}");
    assert!(tree.contains("- qname: `technical/app`"), "{tree}");
    assert!(
        tree.contains("（qname: `technical/app/position`）"),
        "{tree}"
    );
    assert!(tree.contains("应用入口"), "{tree}");
}

#[test]
fn repack_keeps_objects_readable() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| arche_in(temp.path(), args);
    run(&["create", "technical-system", "--name", "app"]);
    run(&["repack"]);
    let shown = run(&["show", "technical/app"]);
    assert!(shown.contains("TechnicalSystem"), "{shown}");
    run(&["gc"]);
    let shown = run(&["show", "technical/app"]);
    assert!(shown.contains("TechnicalSystem"), "{shown}");
}

#[test]
fn built_in_help_covers_objects_and_fields() {
    let objects = arche().args(["help", "objects"]).output().unwrap();
    assert!(objects.status.success(), "{objects:?}");
    let text = String::from_utf8(objects.stdout).unwrap();
    assert!(text.contains("TechnicalMethod"));
    assert!(text.contains("RequirementStory"));

    let technical = arche().args(["help", "technical"]).output().unwrap();
    assert!(technical.status.success(), "{technical:?}");
    let text = String::from_utf8(technical.stdout).unwrap();
    assert!(text.contains("arche create technical-class"));
    assert!(text.contains("内联 topic 列表"));

    let document = arche().args(["help", "document"]).output().unwrap();
    assert!(!document.status.success(), "{document:?}");
    let doc = arche().args(["doc"]).output().unwrap();
    assert!(!doc.status.success(), "{doc:?}");
    let show = arche().args(["show", "--help"]).output().unwrap();
    assert!(show.status.success(), "{show:?}");
    let show = String::from_utf8(show.stdout).unwrap();
    assert!(show.contains("--recursive"), "{show}");
    assert!(show.contains("--with-qname"), "{show}");

    let fields = arche().args(["help", "fields"]).output().unwrap();
    assert!(fields.status.success(), "{fields:?}");
    let text = String::from_utf8(fields.stdout).unwrap();
    assert!(text.contains("TechnicalClass"));
    assert!(text.contains("DocumentParagraphList"));

    let story = arche()
        .args(["help", "requirement-story"])
        .output()
        .unwrap();
    assert!(story.status.success(), "{story:?}");
    let text = String::from_utf8(story.stdout).unwrap();
    assert!(text.contains("RequirementStory"));
    assert!(text.contains("arche create requirement-story"));
    assert!(text.contains("protagonist"));
    assert!(text.contains("用户旅程"));
    assert!(text.contains("arche update"));
    assert!(text.contains("--supporter"));
    assert!(text.contains("快递员"));
    assert!(text.contains("仓库管理员"));
    assert!(text.contains("全部过程"));
    assert!(text.contains("always"));
    assert!(text.contains("rarely"));
    assert!(text.contains("主角经历本故事"));
    assert!(text.contains("客户回访"));
    assert!(text.contains("罗大虎"));
    assert!(text.contains("多渠道订单履约"));
    assert!(text.contains("陈立"));
    assert!(text.contains("常见反例"));
    assert!(text.contains("线下活动"));
    assert!(text.contains("系统交互"));
    assert!(text.contains("requirement/system/governance"));
    assert!(!text.contains("requirement/system/治理"));

    let removed_story_help = arche().args(["help", "story"]).output().unwrap();
    assert!(
        !removed_story_help.status.success(),
        "{removed_story_help:?}"
    );

    let requirement = arche().args(["help", "requirement"]).output().unwrap();
    let requirement = String::from_utf8(requirement.stdout).unwrap();
    assert!(requirement.contains("项目启动阶段"));
    assert!(requirement.contains("交叉验证阶段"));
    assert!(requirement.contains("验证规则 1：用户需求分析"));
    assert!(requirement.contains("验证规则 20：越界与术语"));
    assert!(requirement.contains("现有实现核对"));
    assert!(requirement.contains("行为差异"));
    assert!(requirement.contains("衍生需求"));
    assert!(requirement.contains("需求的故事集合完整性"));
    assert!(requirement.contains("模块功能闭环"));
    assert!(requirement.contains("arche help requirement-user"));
    assert!(!requirement.contains("display_name, age, occupation"));
    assert!(!requirement.contains("arche create requirement-user"));

    let user = arche().args(["help", "requirement-user"]).output().unwrap();
    assert!(user.status.success(), "{user:?}");
    let user = String::from_utf8(user.stdout).unwrap();
    assert!(user.contains("display_name  String"));
    assert!(user.contains("写法："));
    assert!(user.contains("人物设定约束"));
    assert!(user.contains("arche help requirement"));
    assert!(user.contains("arche update <qname>"));
    assert!(!user.contains("<user-qname>"));
    assert!(user.contains("假想使用者"));
    assert!(user.contains("不是真实人物"));
    assert!(user.contains("禁止使用真实人物"));
    assert!(user.contains("situations  字符串列表"));
    assert!(user.contains("罗大虎"));
    assert!(user.contains("needs  字符串列表"));
    assert!(user.contains("自己专心负责设计环节"));

    for (topic, expected) in [
        ("requirement-system", "用户能够单独感知、识别和使用"),
        ("requirement-module", "完成与该概念相关的功能闭环"),
        ("requirement-function", "独立产生信息流动"),
        ("interaction", "把需求功能落成用户可感知的界面或命令行描述"),
        (
            "interaction-system",
            "InteractionSystem 是一个 RequirementSystem 在交互空间中的对应物",
        ),
        ("interaction-page", "用户在同一个任务上下文里持续停留的界面"),
        (
            "interaction-flow",
            "一个有用户可见交互的 RequirementFunction",
        ),
    ] {
        let output = arche().args(["help", topic]).output().unwrap();
        assert!(output.status.success(), "{topic}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(expected), "{topic}: {text}");
    }

    let module = arche()
        .args(["help", "requirement-module"])
        .output()
        .unwrap();
    let module = String::from_utf8(module.stdout).unwrap();
    assert!(module.contains("订单管理"), "{module}");
    assert!(module.contains("测试流程"), "{module}");
    assert!(module.contains("不列举模块内的具体功能"), "{module}");
    assert!(module.contains("订单的创建、编辑和删除"), "{module}");

    let function = arche()
        .args(["help", "requirement-function"])
        .output()
        .unwrap();
    let function = String::from_utf8(function.stdout).unwrap();
    assert!(function.contains("type  功能类型"), "{function}");
    assert!(function.contains("position  DocumentText"), "{function}");
    assert!(function.contains("inputs  字符串列表"), "{function}");
    assert!(function.contains("outputs  字符串列表"), "{function}");
    assert!(function.contains("effects  字符串列表"), "{function}");
    assert!(function.contains("--precondition"), "{function}");
    assert!(function.contains("--input"), "{function}");
    assert!(function.contains("--output"), "{function}");
    assert!(function.contains("--effect"), "{function}");
    assert!(function.contains("arche batch"), "{function}");
    assert!(
        function.contains("--type <operation|action|display|notification>"),
        "{function}"
    );
}

#[test]
fn requirement_function_create_update_and_batch_accept_all_fields() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| arche_in(temp.path(), args);
    run(&[
        "create",
        "requirement-system",
        "--name",
        "shop",
        "--display-name",
        "商城",
    ]);
    run(&[
        "create",
        "requirement-module",
        "--name",
        "order",
        "--parent",
        "requirement/system/shop",
        "--display-name",
        "订单管理",
    ]);

    let created = run(&[
        "create",
        "requirement-function",
        "--name",
        "create-order",
        "--parent",
        "requirement/system/shop/order",
        "--display-name",
        "创建订单",
        "--type",
        "operation",
        "--position",
        "创建一个新订单",
        "--precondition",
        "用户已登录",
        "--precondition",
        "订单不处于关闭状态",
        "--input",
        "订单商品",
        "--input",
        "订单数量",
        "--output",
        "创建订单是否成功",
        "--output",
        "新订单编号",
        "--effect",
        "产生一条新订单",
        "--effect",
        "订单状态变为待审核",
    ]);
    let qname = created.lines().next().unwrap().to_string();
    let shown = run(&["show", &qname, "--format", "json"]);
    for expected in [
        "用户已登录",
        "订单不处于关闭状态",
        "订单商品",
        "订单数量",
        "创建订单是否成功",
        "新订单编号",
        "产生一条新订单",
        "订单状态变为待审核",
    ] {
        assert!(shown.contains(expected), "{shown}");
    }

    run(&[
        "update",
        &qname,
        "--precondition",
        "用户具有管理员权限",
        "--output",
        "创建订单结果",
    ]);
    let shown = run(&["show", &qname, "--format", "json"]);
    assert!(shown.contains("用户具有管理员权限"), "{shown}");
    assert!(shown.contains("创建订单结果"), "{shown}");
    assert!(!shown.contains("用户已登录"), "{shown}");
    assert!(!shown.contains("创建订单是否成功"), "{shown}");

    let plan = temp.path().join("functions.json");
    fs::write(
        &plan,
        r#"{
          "objects": [
            {
              "kind": "requirement-function",
              "name": "cancel-order",
              "parent": "requirement/system/shop/order",
              "display_name": "取消订单",
              "type": "operation",
              "position": "取消一个未完成订单",
              "preconditions": ["用户已登录"],
              "inputs": ["取消原因"],
              "outputs": ["取消是否成功"],
              "effects": ["订单状态变为已取消"]
            }
          ]
        }"#,
    )
    .unwrap();
    run(&["batch", "--json", plan.to_str().unwrap()]);
    let shown = run(&[
        "show",
        "requirement/system/shop/order/cancel-order",
        "--format",
        "json",
    ]);
    for expected in ["取消订单", "取消原因", "取消是否成功", "订单状态变为已取消"]
    {
        assert!(shown.contains(expected), "{shown}");
    }
}

/// Run `arche check`, which answers non-zero exactly when it printed a problem.
///
/// These tests read the diagnostics on stdout, so the helper asserts the pairing instead of
/// the exit status alone: a check that finds nothing prints nothing and answers zero, and one
/// that finds something answers non-zero (a script or an agent told to stop on failure reads
/// the status).
fn check(current_dir: &std::path::Path, args: &[&str]) -> String {
    let output = arche()
        .current_dir(current_dir)
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout.clone()).unwrap();
    assert_eq!(
        output.status.success(),
        stdout.trim().is_empty(),
        "{args:?}: {output:?}"
    );
    stdout
}

fn arche() -> Command {
    Command::new(env!("CARGO_BIN_EXE_arche"))
}

/// Run one `arche` command in `dir`, assert it succeeded, and answer its stdout.
///
/// This is the shape a new case should use: the command runs in `dir`, its status is
/// asserted where the command runs, and only stdout reaches the case. Some tests drive
/// `arche()` themselves because they inspect the status or stderr ([`arche_status`] is the
/// same thing without the assertion); this helper does not promise to cover those.
fn arche_in(dir: &std::path::Path, args: &[&str]) -> String {
    let output = arche_status(dir, args);
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Run one `arche` command in `dir` and answer its output without judging the status.
fn arche_status(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    arche().current_dir(dir).args(args).output().unwrap()
}

#[test]
fn status_and_diff_name_the_same_changes_in_the_same_order() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| arche_in(temp.path(), args);
    run(&["create", "technical-system", "--name", "app"]);
    run(&["add", "-A"]);
    run(&["commit", "-m", "one"]);
    run(&[
        "create",
        "technical-module",
        "--name",
        "core",
        "--parent",
        "technical/app",
    ]);

    let porcelain = run(&["status", "--porcelain"]);
    let qnames: Vec<&str> = porcelain
        .lines()
        .map(|line| line.split_once('\t').expect("letter and qname").1)
        .collect();
    let diff = run(&["diff"]);
    let diffed: Vec<&str> = diff
        .lines()
        .filter(|line| !line.starts_with("---") && !line.starts_with("+++"))
        .filter(|line| !line.starts_with(' '))
        .map(|line| line.split_once(' ').expect("letter and qname").1)
        .collect();
    assert_eq!(qnames, diffed);
    assert!(qnames.contains(&"technical/app/core"), "{porcelain}");

    // The long format prints the same entries (indented, without the letter).
    let long = run(&["status"]);
    for qname in &qnames {
        assert!(long.contains(&format!(" {}", qname)), "{long}");
    }
}

#[test]
fn a_batch_plan_cannot_carry_a_field_its_kind_has_no_place_for() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let plan = temp.path().join("plan.json");
    fs::write(
        &plan,
        r#"[{"kind":"technical-system","name":"app","display_name":"应用"}]"#,
    )
    .unwrap();
    let refused = arche()
        .current_dir(temp.path())
        .args(["batch", "--json", plan.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("--display-name only applies"), "{stderr}");

    // The refusal happens before the first record is written: a plan the kind cannot
    // take used to create the object first and refuse afterwards, leaving it behind.
    let shown = arche()
        .current_dir(temp.path())
        .args(["show", "technical/app"])
        .output()
        .unwrap();
    assert!(!shown.status.success(), "{shown:?}");

    // The same plan without the field the kind cannot hold is accepted, so the
    // refusal above is about the field and not about the plan shape.
    fs::write(&plan, r#"[{"kind":"technical-system","name":"app"}]"#).unwrap();
    let accepted = arche()
        .current_dir(temp.path())
        .args(["batch", "--json", plan.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(accepted.status.success(), "{accepted:?}");
}

#[test]
fn a_batch_update_replaces_a_reference_list_instead_of_appending() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| arche_in(temp.path(), args);
    for name in ["dev", "ops"] {
        run(&[
            "create",
            "requirement-user",
            "--name",
            name,
            "--display-name",
            name,
            "--occupation",
            "engineer",
            "--priority",
            "core",
            "--situation",
            "work",
            "--need",
            "feedback",
        ]);
    }
    run(&[
        "create",
        "requirement-story",
        "--name",
        "login",
        "--display-name",
        "Login",
    ]);
    let plan = temp.path().join("plan.json");
    for (qnames, expected) in [
        (
            vec!["requirement/user/dev", "requirement/user/ops"],
            "requirement/user/dev, requirement/user/ops",
        ),
        (vec!["requirement/user/dev"], "requirement/user/dev"),
    ] {
        fs::write(
            &plan,
            serde_json::json!([{
                "op": "update",
                "qname": "requirement/story/login",
                "supporters": qnames,
            }])
            .to_string(),
        )
        .unwrap();
        run(&["batch", "--json", plan.to_str().unwrap()]);
        let shown = run(&["show", "requirement/story/login"]);
        assert!(shown.contains(expected), "{shown}");
    }
}

/// A temporary repository, initialised, as every CLI case starts.
///
/// Pair it with [`arche_in`]: `let temp = initialized_repo(); let run = |args| arche_in(temp.path(), args);`
/// New cases use this instead of repeating the `TempDir` + `init` prologue themselves.
fn initialized_repo() -> TempDir {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    temp
}

/// A technical object and its module are created, documented, committed and commented on.
#[test]
fn technical_objects_show_commits_and_comments() {
    let temp = initialized_repo();

    let create = arche()
        .current_dir(temp.path())
        .arg("create")
        .arg("technical-system")
        .arg("--name")
        .arg("app")
        .output()
        .expect("run arche create");
    assert!(create.status.success(), "{:?}", create);
    let stdout = String::from_utf8(create.stdout).unwrap();
    assert!(stdout.contains("technical/app"));

    let show = arche()
        .current_dir(temp.path())
        .arg("show")
        .arg("technical/app")
        .output()
        .expect("run arche show");
    assert!(show.status.success(), "{:?}", show);
    let stdout = String::from_utf8(show.stdout).unwrap();
    assert!(stdout.contains("kind:  TechnicalSystem"));
    assert!(stdout.contains("parent: technical"));

    let module = arche()
        .current_dir(temp.path())
        .arg("create")
        .arg("technical-module")
        .arg("--name")
        .arg("core")
        .arg("--parent")
        .arg("technical/app")
        .output()
        .expect("run arche create module");
    assert!(module.status.success(), "{:?}", module);

    let doc = arche()
        .current_dir(temp.path())
        .args(["update", "technical/app", "--position", "应用入口。"])
        .output()
        .expect("run arche update position");
    assert!(doc.status.success(), "{:?}", doc);

    let show = arche()
        .current_dir(temp.path())
        .arg("show")
        .arg("technical/app")
        .output()
        .expect("run arche show after doc");
    let stdout = String::from_utf8(show.stdout).unwrap();
    assert!(stdout.contains("position: 应用入口。"));
    assert!(stdout.contains("technical/app/module"));

    let add = arche()
        .current_dir(temp.path())
        .arg("add")
        .arg("-A")
        .output()
        .expect("run arche add");
    assert!(add.status.success(), "{:?}", add);

    let commit = arche()
        .current_dir(temp.path())
        .arg("commit")
        .arg("-m")
        .arg("add app")
        .output()
        .expect("run arche commit");
    assert!(commit.status.success(), "{:?}", commit);

    let log = arche()
        .current_dir(temp.path())
        .arg("log")
        .output()
        .expect("run arche log");
    let stdout = String::from_utf8(log.stdout).unwrap();
    assert!(stdout.contains("add app"));

    let comment = arche()
        .current_dir(temp.path())
        .arg("comment")
        .arg("add")
        .arg("technical/app")
        .arg("补充错误码")
        .output()
        .expect("run arche comment add");
    assert!(comment.status.success(), "{:?}", comment);

    let comments = arche()
        .current_dir(temp.path())
        .arg("comment")
        .arg("list")
        .output()
        .expect("run arche comment list");
    let stdout = String::from_utf8(comments.stdout).unwrap();
    assert!(stdout.contains("1\topen\ttechnical/app\t补充错误码"));
    assert!(stdout.contains("补充错误码"));

    let subtree = arche()
        .current_dir(temp.path())
        .args(["comment", "list", "technical/app", "--subtree"])
        .output()
        .expect("run arche comment list --subtree");
    assert!(subtree.status.success(), "{:?}", subtree);
    assert!(
        String::from_utf8(subtree.stdout)
            .unwrap()
            .contains("补充错误码")
    );

    let resolved = arche()
        .current_dir(temp.path())
        .arg("comment")
        .arg("resolve")
        .arg("1")
        .arg("--conclusion")
        .arg("已补充")
        .arg("--agent")
        .arg("reviewer-agent")
        .output()
        .expect("run arche comment resolve");
    assert!(resolved.status.success(), "{:?}", resolved);

    let comments = arche()
        .current_dir(temp.path())
        .arg("comment")
        .arg("list")
        .output()
        .expect("run arche comment list after resolve");
    let stdout = String::from_utf8(comments.stdout).unwrap();
    assert!(stdout.contains("1\tresolved\ttechnical/app\t补充错误码"));
    assert!(stdout.contains("conclusion (by reviewer-agent): 已补充"));
}

/// A concept carries its name and explanation, and is listed under its qname.
#[test]
fn concepts_are_created_and_listed() {
    let temp = initialized_repo();

    let concept = arche()
        .current_dir(temp.path())
        .arg("concept")
        .arg("create")
        .arg("concept/domain/agent")
        .arg("--name")
        .arg("智能体")
        .arg("--explanation")
        .arg("现实中的智能机器")
        .output()
        .expect("run arche concept create");
    assert!(concept.status.success(), "{:?}", concept);

    let concepts = arche()
        .current_dir(temp.path())
        .arg("concept")
        .arg("list")
        .output()
        .expect("run arche concept list");
    let stdout = String::from_utf8(concepts.stdout).unwrap();
    assert!(stdout.contains("concept/domain/agent"));
    assert!(stdout.contains("智能体"));
}

/// The requirement objects (system, module, user, function, story) accept their fields,
/// references and batch import, and the recursive view lists them.
#[test]
fn requirement_objects_are_created_shown_updated_and_batched() {
    let temp = initialized_repo();

    let system = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-system",
            "--name",
            "仓库系统",
            "--display-name",
            "仓库管理系统",
            "--position",
            "仓库管理平台",
        ])
        .output()
        .expect("run arche create requirement-system");
    assert!(system.status.success(), "{:?}", system);
    let shown_system = arche()
        .current_dir(temp.path())
        .args(["show", "requirement/system/仓库系统", "--format", "json"])
        .output()
        .expect("run arche show requirement-system");
    let shown_system = String::from_utf8(shown_system.stdout).unwrap();
    assert!(shown_system.contains("仓库管理平台"), "{shown_system}");
    assert!(
        shown_system.contains("\"display_name\":\"仓库管理系统\""),
        "{shown_system}"
    );

    let module = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-module",
            "--name",
            "订单管理",
            "--parent",
            "requirement/system/仓库系统",
            "--display-name",
            "订单管理",
            "--position",
            "围绕订单概念，完成订单从创建到完成或取消的管理",
        ])
        .output()
        .expect("run arche create requirement-module");
    assert!(module.status.success(), "{:?}", module);
    let shown_module = arche()
        .current_dir(temp.path())
        .args([
            "show",
            "requirement/system/仓库系统/订单管理",
            "--format",
            "json",
        ])
        .output()
        .expect("run arche show requirement-module");
    let shown_module = String::from_utf8(shown_module.stdout).unwrap();
    assert!(
        shown_module.contains("\"display_name\":\"订单管理\""),
        "{shown_module}"
    );
    assert!(shown_module.contains("围绕订单概念"), "{shown_module}");

    let user = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-user",
            "--name",
            "project-sponsor",
            "--display-name",
            "李明",
            "--age",
            "35",
            "--occupation",
            "管理员",
            "--priority",
            "primary",
            "--situation",
            "负责首次部署",
            "--need",
            "能够初始化平台",
        ])
        .output()
        .expect("run arche create requirement-user");
    assert!(user.status.success(), "{:?}", user);
    let stdout = String::from_utf8(user.stdout).unwrap();
    assert!(stdout.contains("requirement/user/"));
    let user_qname = stdout.lines().next().expect("user qname").to_string();
    let shown_user = arche()
        .current_dir(temp.path())
        .args(["show", &user_qname])
        .output()
        .expect("run arche show user");
    let shown_text = String::from_utf8(shown_user.stdout).unwrap();
    assert!(shown_text.contains("occupation: 管理员"), "{shown_text}");
    assert!(shown_text.contains("age: 35"), "{shown_text}");
    assert!(
        shown_text.contains("priority: 主要用户（primary）"),
        "{shown_text}"
    );
    let shown_json = arche()
        .current_dir(temp.path())
        .args(["show", &user_qname, "--format", "json"])
        .output()
        .expect("run arche show user JSON");
    let shown_json = String::from_utf8(shown_json.stdout).unwrap();
    assert!(shown_json.contains("\"display_name\":\"李明\""));
    assert!(shown_json.contains("\"priority\":\"primary\""));
    assert!(shown_json.contains("\"occupation\":\"管理员\""));
    assert!(shown_json.contains("负责首次部署"));
    assert!(shown_json.contains("能够初始化平台"));

    let system_users = arche()
        .current_dir(temp.path())
        .args([
            "update",
            "requirement/system/仓库系统",
            "--user",
            &user_qname,
        ])
        .output()
        .expect("run arche update system users");
    assert!(system_users.status.success(), "{system_users:?}");
    let shown_system = arche()
        .current_dir(temp.path())
        .args(["show", "requirement/system/仓库系统", "--format", "json"])
        .output()
        .expect("run arche show system users");
    let shown_system = String::from_utf8(shown_system.stdout).unwrap();
    assert!(
        shown_system.contains(&format!("\"users\":\"{user_qname}\"")),
        "{shown_system}"
    );

    let json_system = format!(
        r#"{{"display_name":"JSON 系统","position":"JSON 定位","app_form":"Web 应用","users":["{user_qname}"]}}"#
    );
    let created = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-system",
            "--name",
            "json-system",
            "--json",
            &json_system,
        ])
        .output()
        .expect("run arche create --json");
    assert!(created.status.success(), "{created:?}");
    let shown = arche()
        .current_dir(temp.path())
        .args(["show", "requirement/system/json-system", "--format", "json"])
        .output()
        .expect("run arche show JSON-created system");
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.contains("\"display_name\":\"JSON 系统\""), "{shown}");
    assert!(shown.contains("\"app_form\""), "{shown}");
    assert!(
        shown.contains(&format!("\"users\":\"{user_qname}\"")),
        "{shown}"
    );

    let updated_json = r#"{"position":"JSON 更新定位","app_form":"桌面应用"}"#;
    let updated_system = arche()
        .current_dir(temp.path())
        .args([
            "update",
            "requirement/system/json-system",
            "--json",
            updated_json,
        ])
        .output()
        .expect("run arche update --json");
    assert!(updated_system.status.success(), "{updated_system:?}");
    let shown = arche()
        .current_dir(temp.path())
        .args(["show", "requirement/system/json-system", "--format", "json"])
        .output()
        .expect("run arche show JSON-updated system");
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.contains("JSON 更新定位"), "{shown}");
    assert!(shown.contains("桌面应用"), "{shown}");

    let updated = arche()
        .current_dir(temp.path())
        .args([
            "update",
            &user_qname,
            "--display-name",
            "王强",
            "--age",
            "36",
            "--occupation",
            "平台负责人",
            "--priority",
            "core",
            "--situation",
            "平台首次上线缺少初始化流程",
            "--need",
            "希望快速完成平台初始化",
        ])
        .output()
        .expect("run arche update requirement-user");
    assert!(updated.status.success(), "{updated:?}");
    let shown_json = arche()
        .current_dir(temp.path())
        .args(["show", &user_qname, "--format", "json"])
        .output()
        .expect("run arche show updated user JSON");
    let shown_json = String::from_utf8(shown_json.stdout).unwrap();
    assert!(
        shown_json.contains("\"display_name\":\"王强\""),
        "{shown_json}"
    );
    assert!(shown_json.contains("\"age\":\"36\""), "{shown_json}");
    assert!(
        shown_json.contains("\"occupation\":\"平台负责人\""),
        "{shown_json}"
    );
    assert!(shown_json.contains("\"priority\":\"core\""), "{shown_json}");
    assert!(
        shown_json.contains("平台首次上线缺少初始化流程"),
        "{shown_json}"
    );
    assert!(shown_json.contains("负责首次部署"), "{shown_json}");
    assert!(
        shown_json.contains("希望快速完成平台初始化"),
        "{shown_json}"
    );

    let plan = temp.path().join("users.json");
    fs::write(
        &plan,
        r#"{
          "objects": [
            {
              "kind": "requirement-user",
              "name": "warehouse-admin",
              "display_name": "张三",
              "age": "30",
              "occupation": "仓管员",
              "priority": "primary",
              "situations": ["负责仓库日常收货"],
              "needs": ["希望快速完成收货登记"]
            }
          ]
        }"#,
    )
    .unwrap();
    let batch = arche()
        .current_dir(temp.path())
        .args(["batch", "--json", plan.to_str().unwrap()])
        .output()
        .expect("run arche batch users");
    assert!(batch.status.success(), "{batch:?}");
    let batched = arche()
        .current_dir(temp.path())
        .args([
            "show",
            "requirement/user/warehouse-admin",
            "--format",
            "json",
        ])
        .output()
        .expect("run arche show batched user");
    let batched = String::from_utf8(batched.stdout).unwrap();
    assert!(batched.contains("\"display_name\":\"张三\""), "{batched}");
    assert!(batched.contains("\"priority\":\"primary\""), "{batched}");
    assert!(batched.contains("负责仓库日常收货"), "{batched}");
    assert!(batched.contains("希望快速完成收货登记"), "{batched}");

    let function = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-function",
            "--name",
            "创建订单",
            "--parent",
            "requirement/system/仓库系统/订单管理",
            "--display-name",
            "创建订单",
            "--type",
            "operation",
            "--position",
            "创建一个新订单",
        ])
        .output()
        .expect("run arche create requirement-function");
    assert!(function.status.success(), "{:?}", function);
    let function_qname = String::from_utf8(function.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    let shown_function = arche()
        .current_dir(temp.path())
        .args(["show", &function_qname, "--format", "json"])
        .output()
        .expect("run arche show requirement-function");
    let shown_function = String::from_utf8(shown_function.stdout).unwrap();
    assert!(
        shown_function.contains("\"display_name\":\"创建订单\""),
        "{shown_function}"
    );
    assert!(
        shown_function.contains("\"type\":\"operation\""),
        "{shown_function}"
    );
    assert!(
        shown_function.contains("创建一个新订单"),
        "{shown_function}"
    );

    let fields = arche()
        .current_dir(temp.path())
        .args([
            "update",
            &function_qname,
            "--precondition",
            "用户已登录",
            "--input",
            "入库商品",
            "--output",
            "创建订单是否成功",
            "--effect",
            "产生一条新订单",
        ])
        .output()
        .expect("run arche update function fields");
    assert!(fields.status.success(), "{fields:?}");
    let shown_function = arche()
        .current_dir(temp.path())
        .args(["show", &function_qname, "--format", "json"])
        .output()
        .expect("run arche show requirement-function preconditions");
    let shown_function = String::from_utf8(shown_function.stdout).unwrap();
    assert!(
        shown_function.contains("\"type\":\"DocumentList\""),
        "{shown_function}"
    );
    assert!(shown_function.contains("用户已登录"), "{shown_function}");
    assert!(shown_function.contains("入库商品"), "{shown_function}");
    assert!(
        shown_function.contains("创建订单是否成功"),
        "{shown_function}"
    );
    assert!(
        shown_function.contains("产生一条新订单"),
        "{shown_function}"
    );

    let missing_type = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-function",
            "--name",
            "缺少类型",
            "--parent",
            "requirement/system/仓库系统/订单管理",
            "--display-name",
            "缺少类型",
        ])
        .output()
        .expect("run arche create requirement-function without type");
    assert!(!missing_type.status.success(), "{missing_type:?}");

    let updated_function = arche()
        .current_dir(temp.path())
        .args(["update", &function_qname, "--type", "display"])
        .output()
        .expect("run arche update requirement-function type");
    assert!(updated_function.status.success(), "{updated_function:?}");
    let shown_function = arche()
        .current_dir(temp.path())
        .args(["show", &function_qname, "--format", "json"])
        .output()
        .expect("run arche show updated requirement-function");
    let shown_function = String::from_utf8(shown_function.stdout).unwrap();
    assert!(
        shown_function.contains("\"type\":\"display\""),
        "{shown_function}"
    );

    let story = arche()
        .current_dir(temp.path())
        .args(["requirement", "create", "story", "create-order"])
        .output()
        .expect("run arche requirement create story");
    assert!(story.status.success(), "{:?}", story);
    let story_qname = String::from_utf8(story.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    let frequency = arche()
        .current_dir(temp.path())
        .args(["update", &story_qname, "--frequency", "often"])
        .output()
        .expect("run arche update story frequency");
    assert!(frequency.status.success(), "{frequency:?}");

    let supporter = arche()
        .current_dir(temp.path())
        .args([
            "create",
            "requirement-user",
            "--name",
            "order-reviewer",
            "--display-name",
            "王芳",
            "--occupation",
            "审核员",
            "--priority",
            "secondary",
        ])
        .output()
        .expect("run arche create requirement-user for story supporter");
    assert!(supporter.status.success(), "{supporter:?}");
    let supporter_qname = String::from_utf8(supporter.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();

    for (flag, target) in [
        ("--protagonist", user_qname.as_str()),
        ("--supporter", supporter_qname.as_str()),
        ("--function", function_qname.as_str()),
    ] {
        let set = arche()
            .current_dir(temp.path())
            .args(["update", &story_qname, flag, target])
            .output()
            .expect("run arche update reference flag");
        assert!(set.status.success(), "{flag}: {set:?}");
    }
    let shown = arche()
        .current_dir(temp.path())
        .args(["show", &story_qname])
        .output()
        .expect("run arche show story");
    assert!(shown.status.success(), "{shown:?}");
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(shown.contains("protagonist"), "{shown}");
    assert!(shown.contains("supporters"), "{shown}");
    assert!(shown.contains("经常（often）"), "{shown}");
    assert!(shown.contains(&user_qname), "{shown}");
    assert!(shown.contains(&supporter_qname), "{shown}");
    assert!(shown.contains(&function_qname), "{shown}");

    let tree = arche()
        .current_dir(temp.path())
        .args([
            "show",
            "requirement",
            "--format",
            "md",
            "--recursive",
            "--with-qname",
        ])
        .output()
        .expect("run arche show recursive requirements");
    assert!(tree.status.success(), "{tree:?}");
    let tree = String::from_utf8(tree.stdout).unwrap();
    assert!(tree.contains("# requirement\n"), "{tree}");
    assert!(tree.contains(&format!("- qname: `{user_qname}`")), "{tree}");
    assert!(tree.contains(&function_qname), "{tree}");
    assert!(tree.contains("type: 展示"), "{tree}");
    assert!(tree.contains("## needs"), "{tree}");
    assert!(tree.contains("- 希望快速完成收货登记"), "{tree}");

    let list = arche()
        .current_dir(temp.path())
        .arg("requirement")
        .arg("list")
        .output()
        .expect("run arche requirement list");
    let stdout = String::from_utf8(list.stdout).unwrap();
    assert!(stdout.contains("RequirementSystem"));
    assert!(stdout.contains("RequirementModule"));
    assert!(stdout.contains("RequirementUser"));
    assert!(stdout.contains("RequirementStory"));
}

#[test]
fn structure_and_doc_checks_cover_authoring_commands() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| arche_in(temp.path(), args);
    let fail = |args: &[&str]| {
        let output = arche_status(temp.path(), args);
        assert!(!output.status.success(), "{args:?} unexpectedly passed");
        output
    };

    run(&["create", "technical-system", "--name", "app"]);
    run(&[
        "create",
        "technical-module",
        "--name",
        "core",
        "--parent",
        "technical/app",
    ]);
    run(&[
        "create",
        "technical-namespace",
        "--name",
        "ns",
        "--parent",
        "technical",
    ]);
    run(&[
        "create",
        "technical-class",
        "--name",
        "Foo",
        "--namespace",
        "technical/namespace/ns",
        "--file",
        "technical/file/src/lib.rs",
        "--module",
        "technical/app/core",
        "--source",
        "src/lib.rs:1-10",
    ]);
    let shown = run(&["show", "technical/namespace/ns/Foo"]);
    assert!(shown.contains("file: technical/file/src/lib.rs"), "{shown}");
    assert!(shown.contains("module: technical/app/core"), "{shown}");
    assert!(shown.contains("source:"), "{shown}");

    fail(&["structure", "check"]);
    run(&[
        "structure",
        "assign",
        "technical/namespace/ns/Foo",
        "--parent",
        "technical/app/core",
    ]);
    assert!(run(&["structure", "unassigned"]).trim().is_empty());
    run(&["structure", "check"]);

    assert!(run(&["check"]).is_empty());
    let requirement_check = run(&["check", "requirement"]);
    assert!(requirement_check.is_empty(), "{requirement_check}");
    fail(&["check", "technical"]);
    for qname in [
        "technical/app",
        "technical/app/core",
        "technical/namespace/ns",
        "technical/namespace/ns/Foo",
    ] {
        run(&["update", qname, "--position", "定位"]);
    }
    assert!(run(&["check"]).is_empty());

    run(&["comment", "add", "technical/namespace/ns/Foo", "需要补充"]);
    let listed = run(&["comment", "list", "--open"]);
    assert!(listed.contains("需要补充"));
    run(&["add", "-A"]);
    let commit = run(&["commit", "-m", "baseline", "--author", "tester"]);
    assert_eq!(commit.trim().len(), 64);
    let log = run(&["log"]);
    assert!(log.contains("Author: tester"));
    run(&["comment", "clear"]);
    assert!(!run(&["comment", "list"]).contains("需要补充"));
}

#[test]
fn source_ls_and_cat_read_the_git_checkout() {
    let source = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(source.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.test"]);
    git(&["config", "user.name", "T"]);
    std::fs::create_dir_all(source.path().join("src")).unwrap();
    std::fs::write(source.path().join("src/lib.rs"), "pub fn greet() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);

    let design = TempDir::new().unwrap();
    let init = arche()
        .arg("init")
        .arg(design.path())
        .arg("--source")
        .arg(source.path())
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let run = |args: &[&str]| {
        let output = arche()
            .current_dir(design.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["source", "fetch"]);
    assert_eq!(run(&["source", "ls"]).trim(), "src/lib.rs");
    assert!(run(&["source", "cat", "src/lib.rs"]).contains("greet"));
}

#[test]
fn ssh_pushes_and_fetches_comments() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("project");
    let init = arche().arg("init").arg(&server_repo).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let server_run = |args: &[&str]| {
        let output = arche()
            .current_dir(&server_repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    server_run(&["create", "technical-system", "--name", "app"]);
    server_run(&["add", "-A"]);
    server_run(&["commit", "-m", "init"]);

    let bin = TempDir::new().unwrap();
    let ssh = bin.path().join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nexec '{}' serve --stdio --root '{}'\n",
            env!("CARGO_BIN_EXE_arche"),
            server_repo.display()
        ),
    )
    .unwrap();
    let mut permissions = fs::metadata(&ssh).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&ssh, permissions).unwrap();
    let path = format!(
        "{}:{}",
        bin.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let remote = "ssh://example.test/project";
    let run = |dir: &std::path::Path, args: &[&str]| {
        let output = arche()
            .current_dir(dir)
            .args(args)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    let first = TempDir::new().unwrap();
    let first_repo = first.path().join("repo");
    run(
        first.path(),
        &["clone", remote, first_repo.to_str().unwrap()],
    );
    let added = run(
        &first_repo,
        &["comment", "add", "technical/app", "需要补充"],
    );
    assert!(added.starts_with("comment "));
    run(&first_repo, &["push"]);

    let second = TempDir::new().unwrap();
    let second_repo = second.path().join("repo");
    run(
        second.path(),
        &["clone", remote, second_repo.to_str().unwrap()],
    );
    assert!(run(&second_repo, &["comment", "list", "--open"]).contains("需要补充"));

    run(
        &second_repo,
        &[
            "comment",
            "resolve",
            "1",
            "--conclusion",
            "已补充",
            "--agent",
            "reviewer",
        ],
    );
    run(&second_repo, &["push"]);

    let third = TempDir::new().unwrap();
    let third_repo = third.path().join("repo");
    run(
        third.path(),
        &["clone", remote, third_repo.to_str().unwrap()],
    );
    let listed = run(&third_repo, &["comment", "list"]);
    assert!(listed.contains("resolved"));
    assert!(listed.contains("已补充"));

    run(&third_repo, &["comment", "clear"]);
    run(&third_repo, &["push"]);
    let fourth = TempDir::new().unwrap();
    let fourth_repo = fourth.path().join("repo");
    run(
        fourth.path(),
        &["clone", remote, fourth_repo.to_str().unwrap()],
    );
    assert!(run(&fourth_repo, &["comment", "list"]).trim().is_empty());
}

/// A branch the repository does not have is the listing's answer over stdio as
/// well, for the command a paging client uses (`PAGELIST`) and for the one an older
/// client uses (`LIST <branch>`): the client tells this answer apart from a server
/// error, and it is the same answer HTTP gives.
#[test]
fn the_stdio_listing_answers_a_missing_branch_instead_of_failing() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("project");
    let output = arche().arg("init").arg(&server_repo).output().unwrap();
    assert!(output.status.success(), "init: {output:?}");
    let run_in = |args: &[&str]| {
        let output = arche()
            .current_dir(&server_repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    run_in(&["create", "technical-system", "--name", "app"]);
    run_in(&["add", "-A"]);
    run_in(&["commit", "-m", "init"]);

    let mut child = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(&server_repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "PAGELIST\tmain\t").unwrap();
        writeln!(stdin, "PAGELIST\tnever-pushed\t").unwrap();
        writeln!(stdin, "LIST never-pushed").unwrap();
        stdin.flush().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    let listing = String::from_utf8_lossy(&output.stdout);
    let answers = listing
        .lines()
        .filter(|line| *line == "ERR branch not found")
        .count();
    assert_eq!(
        answers, 2,
        "a branch the repository does not have was not answered as absent:\n{listing}"
    );
    assert!(
        listing.contains("commits/"),
        "the branch the repository has was not listed:\n{listing}"
    );
}

#[test]
fn pull_fast_forwards_keeps_local_commits_and_rejects_divergence() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);

    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );
    let head = |dir: &std::path::Path| {
        run_in(dir, &["log", "--limit", "1"])
            .lines()
            .find_map(|line| line.strip_prefix("commit ").map(str::to_owned))
            .unwrap()
    };

    // Remote advanced: a clean local branch fast-forwards.
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "web"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "remote advance"]);
    let remote_head = head(&server_repo);
    run_in(&client_repo, &["pull"]);
    assert_eq!(head(&client_repo), remote_head);

    // Local advanced: pull must not discard the local commit.
    run_in(
        &client_repo,
        &["create", "technical-system", "--name", "local"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "local work"]);
    let local_head = head(&client_repo);
    run_in(&client_repo, &["pull"]);
    assert_eq!(head(&client_repo), local_head);

    // Both sides advanced: refuse instead of silently resetting.
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "remote2"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "remote divergent"]);
    let output = arche()
        .current_dir(&client_repo)
        .args(["pull"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("diverged"),
        "{output:?}"
    );
}

#[test]
fn pull_rebase_replays_local_changes_on_top_of_remote() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);

    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    run_in(
        &server_repo,
        &[
            "create",
            "requirement-system",
            "--name",
            "req",
            "--display-name",
            "需求",
        ],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "remote requirement"]);

    run_in(
        &client_repo,
        &["create", "technical-system", "--name", "local"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "local technical"]);
    run_in(&client_repo, &["pull", "--rebase"]);
    assert!(run_in(&client_repo, &["show", "requirement/system/req"]).contains("req"));
    assert!(run_in(&client_repo, &["show", "technical/local"]).contains("local"));
    run_in(&client_repo, &["push"]);
}

#[test]
fn pull_rebase_reports_conflicting_objects() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    run_in(
        &server_repo,
        &["update", "technical/app", "--position", "服务端定位"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "remote position"]);
    run_in(
        &client_repo,
        &["update", "technical/app", "--position", "客户端定位"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "local position"]);

    let output = arche()
        .current_dir(&client_repo)
        .args(["pull", "--rebase"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("rebase conflicts"), "{output:?}");
    assert!(stderr.contains("technical/app"), "{output:?}");

    let local = run_in(&client_repo, &["show", "technical/app", "--format", "json"]);
    assert!(local.contains("客户端定位"), "{local}");
    let remote = run_in(
        &client_repo,
        &[
            "show",
            "technical/app",
            "--ref",
            "origin/main",
            "--format",
            "json",
        ],
    );
    assert!(remote.contains("服务端定位"), "{remote}");
}

#[test]
fn pull_rebase_manual_keeps_a_backup_and_resets_to_remote() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    run_in(
        &server_repo,
        &["update", "technical/app", "--position", "服务端定位"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "remote position"]);
    run_in(
        &client_repo,
        &["update", "technical/app", "--position", "客户端定位"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "local position"]);

    let output = arche()
        .current_dir(&client_repo)
        .args(["pull", "--rebase", "--manual"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let backup = stdout
        .lines()
        .find_map(|line| line.strip_prefix("local work preserved on branch "))
        .expect("backup branch");
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("local changes: ") && line.contains("technical/app")),
        "{stdout}"
    );
    assert!(
        run_in(&client_repo, &["show", "technical/app", "--format", "json"]).contains("服务端定位")
    );
    assert!(
        run_in(
            &client_repo,
            &["show", "technical/app", "--ref", backup, "--format", "json",],
        )
        .contains("客户端定位")
    );
    assert!(run_in(&client_repo, &["diff", "--ref", backup]).contains("technical/app"));
}

#[test]
fn pull_discard_resets_the_branch_and_worktree_to_remote() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    run_in(
        &server_repo,
        &["update", "technical/app", "--position", "服务端定位"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "remote position"]);
    run_in(
        &client_repo,
        &["update", "technical/app", "--position", "客户端定位"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "local position"]);
    run_in(
        &client_repo,
        &["update", "technical/app", "--position", "未提交定位"],
    );
    run_in(
        &client_repo,
        &["create", "technical-system", "--name", "leftover"],
    );

    let output = arche()
        .current_dir(&client_repo)
        .args(["pull", "--discard"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        run_in(&client_repo, &["show", "technical/app", "--format", "json"]).contains("服务端定位")
    );
    assert!(
        !run_in(&client_repo, &["show", "technical/app", "--format", "json"])
            .contains("未提交定位")
    );
    let leftover = arche()
        .current_dir(&client_repo)
        .args(["show", "technical/leftover"])
        .output()
        .unwrap();
    assert!(!leftover.status.success(), "{leftover:?}");
    let local = fs::read_to_string(client_repo.join(".arche/refs/heads/main")).unwrap();
    let remote = fs::read_to_string(client_repo.join(".arche/refs/remotes/origin/main")).unwrap();
    assert_eq!(local.trim(), remote.trim());
}

/// A branch the remote deleted - Foundry deletes one after every merge - has no
/// remote tip to discard the local branch to. `fetch` drops the remote-tracking ref
/// of a branch the remote no longer lists, so that ref being absent is the answer
/// "the remote does not have this branch", not a failed read: `pull --discard` says
/// which branch that was instead of failing with "ref ... is not in this repository"
/// after the fetch already changed the repository - and it fails, because nothing was
/// discarded. The exit code is what its caller in the prepare stage reads as "the
/// workspace is at the remote again", and it is not here.
#[test]
fn pull_discard_on_a_branch_the_remote_deleted_keeps_the_local_branch() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    run_in(&client_repo, &["branch", "create", "feature"]);
    run_in(&client_repo, &["checkout", "feature"]);
    run_in(&client_repo, &["push"]);
    // The remote-tracking ref of the branch, so what the prune below removes is a
    // ref this repository had.
    run_in(&client_repo, &["fetch"]);
    run_in(
        &client_repo,
        &["update", "technical/app", "--position", "只在本地的定位"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "local only"]);
    let local = fs::read_to_string(client_repo.join(".arche/refs/heads/feature")).unwrap();
    run_in(&server_repo, &["branch", "delete", "feature"]);

    let output = arche()
        .current_dir(&client_repo)
        .args(["pull", "--discard"])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "a pull --discard that discarded nothing reported success: {output:?}"
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("does not have branch feature"),
        "a pull --discard of a deleted branch did not say which branch it was: {stderr}"
    );
    assert!(
        stderr.contains("unchanged"),
        "a pull --discard of a deleted branch did not say nothing was moved: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(client_repo.join(".arche/refs/heads/feature")).unwrap(),
        local,
        "a branch the remote does not have was reset to something"
    );
    assert!(
        !client_repo
            .join(".arche/refs/remotes/origin/feature")
            .exists(),
        "the remote-tracking ref of a branch the remote deleted was kept"
    );
}

#[test]
fn pull_rebase_on_a_new_local_branch_is_a_noop() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );
    run_in(&client_repo, &["branch", "create", "feature"]);
    run_in(&client_repo, &["checkout", "feature"]);

    let output = arche()
        .current_dir(&client_repo)
        .args(["pull", "--rebase"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// A comment a review resolved is closed wherever it is read last, and the
/// command that reads the remote's comments is not what reopens it: `fetch`
/// (what `agent-runtime` runs when it prepares a stage) and `pull` both merge
/// the remote snapshot, so a resolve that has not been pushed yet - and the
/// conclusion written with it - stays here.
#[test]
fn fetch_and_pull_keep_a_local_comment_resolution_the_remote_has_not_seen() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    let added = run_in(
        &client_repo,
        &["comment", "add", "technical/app", "评论内容"],
    );
    let id = added.trim().strip_prefix("comment ").expect("comment id");
    run_in(&client_repo, &["push"]);
    run_in(
        &client_repo,
        &[
            "comment",
            "resolve",
            id,
            "--conclusion",
            "已修改",
            "--agent",
            "agent",
        ],
    );

    for command in [vec!["fetch"], vec!["pull"], vec!["pull", "--rebase"]] {
        let output = arche()
            .current_dir(&client_repo)
            .args(&command)
            .output()
            .unwrap();
        assert!(output.status.success(), "{command:?}: {output:?}");
        assert_eq!(run_in(&client_repo, &["comment", "list", "--open"]), "");
        assert!(
            run_in(&client_repo, &["comment", "list"])
                .contains(&format!("{id}\tresolved\ttechnical/app")),
            "local resolution must survive {command:?}"
        );
    }
}

/// The other direction, which the local-copy-wins rule could not do: another
/// workspace resolved a comment this one already has, so the merge has to bring
/// that resolution in - otherwise this workspace reviews a closed comment again
/// and its own conclusion overwrites the one that was written first.
#[test]
fn fetch_brings_in_a_comment_resolution_another_workspace_pushed() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    let reviewer = TempDir::new().unwrap();
    let reviewer_repo = reviewer.path().join("reviewer");
    let reader = TempDir::new().unwrap();
    let reader_repo = reader.path().join("reader");
    for (dir, repo) in [
        (reviewer.path(), &reviewer_repo),
        (reader.path(), &reader_repo),
    ] {
        run_in(
            dir,
            &[
                "clone",
                server_repo.to_str().unwrap(),
                repo.to_str().unwrap(),
            ],
        );
    }

    let added = run_in(
        &reviewer_repo,
        &["comment", "add", "technical/app", "评论内容"],
    );
    let id = added.trim().strip_prefix("comment ").expect("comment id");
    run_in(&reviewer_repo, &["push"]);
    run_in(&reader_repo, &["fetch"]);
    assert!(
        run_in(&reader_repo, &["comment", "list", "--open"]).contains(&format!("{id}\topen")),
        "the reader must see the comment it is asked to review"
    );

    run_in(
        &reviewer_repo,
        &[
            "comment",
            "resolve",
            id,
            "--conclusion",
            "已修改",
            "--agent",
            "reviewer-agent",
        ],
    );
    run_in(&reviewer_repo, &["push"]);

    // `pull --rebase` is the path that used to keep the local copy of every
    // comment it already had, so this resolution never arrived.
    run_in(&reader_repo, &["pull", "--rebase"]);
    assert_eq!(
        run_in(&reader_repo, &["comment", "list", "--open"]),
        "",
        "a resolution another workspace pushed must arrive with the pull"
    );
    let listed = run_in(&reader_repo, &["comment", "list"]);
    assert!(listed.contains("resolved"), "{listed}");
    assert!(listed.contains("已修改"), "{listed}");
}

#[test]
fn push_only_sends_the_current_branch() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);
    run_in(&server_repo, &["branch", "create", "stale"]);

    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );
    // The server advances an unrelated branch while the client works on main.
    run_in(&server_repo, &["checkout", "stale"]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "other"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "advance stale"]);

    run_in(
        &client_repo,
        &["create", "technical-system", "--name", "local"],
    );
    run_in(&client_repo, &["add", "-A"]);
    run_in(&client_repo, &["commit", "-m", "advance main"]);
    run_in(&client_repo, &["push"]);
}

#[test]
fn push_creates_a_missing_remote_branch() {
    let server = TempDir::new().unwrap();
    let server_repo = server.path().join("server");
    let run_in = |dir: &std::path::Path, args: &[&str]| arche_in(dir, args);
    run_in(server.path(), &["init", server_repo.to_str().unwrap()]);
    run_in(
        &server_repo,
        &["create", "technical-system", "--name", "app"],
    );
    run_in(&server_repo, &["add", "-A"]);
    run_in(&server_repo, &["commit", "-m", "init"]);

    let client = TempDir::new().unwrap();
    let client_repo = client.path().join("client");
    run_in(
        client.path(),
        &[
            "clone",
            server_repo.to_str().unwrap(),
            client_repo.to_str().unwrap(),
        ],
    );

    run_in(&client_repo, &["checkout", "-b", "tasks/t1"]);
    run_in(&client_repo, &["push"]);

    let branches = run_in(&server_repo, &["branch", "list"]);
    assert!(branches.contains("tasks/t1"), "{branches}");
}

#[test]
fn clone_inherits_the_source_url() {
    let source = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(source.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.test"]);
    git(&["config", "user.name", "T"]);
    std::fs::write(source.path().join("main.rs"), "fn main() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);

    let design = TempDir::new().unwrap();
    let output = arche()
        .arg("init")
        .arg(design.path())
        .arg("--source")
        .arg(source.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let clone = TempDir::new().unwrap();
    let destination = clone.path().join("repo");
    let output = arche()
        .arg("clone")
        .arg(design.path())
        .arg(&destination)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let run = |args: &[&str]| {
        let output = arche()
            .current_dir(&destination)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["source", "fetch"]);
    assert_eq!(run(&["source", "ls"]).trim(), "main.rs");
    assert!(run(&["source", "cat", "main.rs"]).contains("fn main"));
}

#[test]
fn requirement_check_reports_each_field_as_a_diagnostic() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| {
        arche_in(temp.path(), args);
    };
    run(&[
        "create",
        "requirement-user",
        "--name",
        "alice",
        "--display-name",
        "张三",
    ]);

    let stdout = check(temp.path(), &["check", "requirement"]);
    assert!(stdout.starts_with("error[missing-field]:"), "{stdout}");
    for expected in [
        "requirement/user/alice (RequirementUser)",
        "field: occupation",
        "field: situations",
        "field: needs",
        "field: priority",
        "field: stories",
        "= help: 运行 `arche help requirement-user`",
    ] {
        assert!(stdout.contains(expected), "missing {expected:?}:\n{stdout}");
    }
}

#[test]
fn requirement_check_rejects_fields_forbidden_by_function_type() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| {
        arche_in(temp.path(), args);
    };
    run(&[
        "create",
        "requirement-system",
        "--name",
        "app",
        "--display-name",
        "应用",
    ]);
    run(&[
        "create",
        "requirement-module",
        "--name",
        "core",
        "--parent",
        "requirement/system/app",
        "--display-name",
        "核心",
    ]);
    run(&[
        "create",
        "requirement-function",
        "--name",
        "close",
        "--parent",
        "requirement/system/app/core",
        "--display-name",
        "关闭",
        "--type",
        "action",
    ]);
    run(&[
        "update",
        "requirement/system/app/core/close",
        "--input",
        "不应出现的输入",
        "--output",
        "不应出现的输出",
    ]);

    let stdout = check(temp.path(), &["check", "requirement"]);
    assert!(stdout.contains("field-not-allowed"), "{stdout}");
    for expected in [
        "动作由系统发起，不能有用户输入",
        "动作不直接向用户展示信息，不能有输出",
        "field: inputs",
        "field: outputs",
    ] {
        assert!(stdout.contains(expected), "missing {expected:?}:\n{stdout}");
    }
}

#[test]
fn clone_stops_when_ssh_closes_the_connection() {
    let bin = TempDir::new().unwrap();
    let ssh = bin.path().join("ssh");
    fs::write(&ssh, "#!/bin/sh\nexit 0\n").unwrap();
    let mut permissions = fs::metadata(&ssh).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&ssh, permissions).unwrap();

    let destination = TempDir::new().unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let mut child = arche()
        .arg("clone")
        .arg("ssh://example.test/project")
        .arg(destination.path().join("repo"))
        .env("PATH", format!("{}:{path}", bin.path().display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success(), "ssh closure must fail the clone");
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("arche clone looped after ssh closed the connection");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// A `REFS` this server cannot answer is one `ERR` line and no `END` - the session goes on
/// with the next command - so the client has to read that line as the answer. Taking it for
/// a branch name and waiting for `END` leaves the two ends waiting on each other, with no
/// timeout to end it and no error to report.
#[test]
fn a_ref_the_server_cannot_read_ends_the_ssh_transfer_with_its_reason() {
    let server = TempDir::new().unwrap();
    let repo = server.path().join("project");
    let init = arche().arg("init").arg(&repo).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    // A ref whose content is not a hash is what a killed older version's in-place write
    // leaves, and it is a ref listing this repository cannot compute.
    fs::write(repo.join(".arche/refs/heads/main"), b"truncated").unwrap();

    let bin = TempDir::new().unwrap();
    let ssh = bin.path().join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nexec '{}' serve --stdio --root '{}'\n",
            env!("CARGO_BIN_EXE_arche"),
            repo.display()
        ),
    )
    .unwrap();
    let mut permissions = fs::metadata(&ssh).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&ssh, permissions).unwrap();

    let destination = TempDir::new().unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    let mut child = arche()
        .arg("clone")
        .arg("ssh://example.test/project")
        .arg(destination.path().join("repo"))
        .env("PATH", format!("{}:{path}", bin.path().display()))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                !status.success(),
                "a ref listing this server cannot answer was cloned"
            );
            let mut stderr = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            assert!(
                stderr.contains("ERR"),
                "the clone did not report what the server said: {stderr}"
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("arche clone waited for an answer the server never sent");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn stdio_serves_the_recorded_source_url() {
    let design = TempDir::new().unwrap();
    let source = "git@example.test:app.git";
    let init = arche()
        .arg("init")
        .arg(design.path())
        .arg("--source")
        .arg(source)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");

    let mut child = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(design.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "SOURCE").unwrap();
    stdin.flush().unwrap();
    let mut header = String::new();
    stdout.read_line(&mut header).unwrap();
    let len: usize = header.trim().strip_prefix("OK ").unwrap().parse().unwrap();
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body).unwrap();
    assert_eq!(String::from_utf8(body).unwrap(), source);
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn requirement_story_display_name_is_required_and_updated() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    let missing = arche()
        .current_dir(temp.path())
        .args(["create", "requirement-story", "--name", "checkout"])
        .output()
        .unwrap();
    assert!(!missing.status.success(), "{missing:?}");
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("requires --display-name"),
        "{missing:?}"
    );

    run(&[
        "create",
        "requirement-story",
        "--name",
        "checkout",
        "--display-name",
        "结账",
    ]);
    let shown = run(&["show", "requirement/story/checkout", "--format", "json"]);
    assert!(shown.contains("\"display_name\":\"结账\""), "{shown}");

    run(&[
        "update",
        "requirement/story/checkout",
        "--display-name",
        "重新结账",
    ]);
    let shown = run(&["show", "requirement/story/checkout", "--format", "json"]);
    assert!(shown.contains("\"display_name\":\"重新结账\""), "{shown}");
}

/// `arche help <kind>` prints that kind's section of `design.md` and nothing more.
///
/// `design.md` has one heading that names three kinds at once
/// (`RequirementSystem / RequirementModule / RequirementFunction`); matching headings by
/// equality printed nothing for all three, and stopping sections at the next *known* kind line
/// ran `RequirementStory` on into the sections after it.
#[test]
fn help_prints_one_design_section() {
    for kind in [
        "requirementsystem",
        "requirementmodule",
        "requirementfunction",
    ] {
        let output = arche().args(["help", kind]).output().unwrap();
        assert!(output.status.success(), "{kind}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("定义：需求空间的分层"), "{kind}: {stdout}");
    }
    let story = arche().args(["help", "requirementstory"]).output().unwrap();
    assert!(story.status.success(), "{story:?}");
    let stdout = String::from_utf8(story.stdout).unwrap();
    assert!(stdout.starts_with("RequirementStory"), "{stdout}");
    assert!(
        !stdout.contains("Concept"),
        "the story section ran into the sections after it: {stdout}"
    );
}

/// `--require-ui-mockups` is a judgement about the interaction space. Given with the
/// requirement space it used to be accepted and never applied, so a script that expected the
/// mockup rule to be enforced read a pass; it is refused instead.
#[test]
fn require_ui_mockups_is_refused_where_it_cannot_be_judged() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let output = arche()
        .current_dir(temp.path())
        .args(["check", "requirement", "--require-ui-mockups"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("--require-ui-mockups asks about the interaction space"),
        "{stderr}"
    );
}

#[test]
fn interaction_space_create_show_check() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&[
        "create",
        "requirement-system",
        "--name",
        "platform",
        "--display-name",
        "平台",
    ]);
    run(&[
        "create",
        "requirement-module",
        "--parent",
        "requirement/system/platform",
        "--name",
        "task",
        "--display-name",
        "任务",
    ]);
    run(&[
        "create",
        "requirement-function",
        "--parent",
        "requirement/system/platform/task",
        "--name",
        "start",
        "--display-name",
        "启动任务",
        "--type",
        "operation",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "platform",
        "--requirement-system",
        "requirement/system/platform",
        "--medium",
        "ui",
    ]);
    run(&[
        "create",
        "interaction-page",
        "--parent",
        "interaction/system/platform",
        "--name",
        "home",
        "--display-name",
        "首页",
        "--position",
        "显示首页",
    ]);
    run(&[
        "create",
        "interaction-button",
        "--parent",
        "interaction/system/platform/page/home",
        "--name",
        "start",
        "--display-name",
        "启动",
        "--position",
        "启动任务",
    ]);
    run(&[
        "create",
        "interaction-flow",
        "--parent",
        "interaction/flow",
        "--function",
        "requirement/system/platform/task/start",
        "--description",
        "用户点击启动按钮。",
    ]);
    run(&[
        "update",
        "interaction/system/platform",
        "--entry",
        "interaction/system/platform/page/home",
    ]);
    run(&[
        "update",
        "interaction/flow/start",
        "--element",
        "interaction/system/platform/page/home",
        "--element",
        "interaction/system/platform/page/home/element/start",
    ]);

    let before = check(temp.path(), &["check", "interaction"]);
    assert!(before.contains("properties.text: missing"), "{before}");
    run(&[
        "update",
        "interaction/system/platform/page/home/element/start",
        "--text",
        "启动",
    ]);
    let after = check(temp.path(), &["check", "interaction"]);
    assert!(after.trim().is_empty(), "{after}");

    let shown = run(&["show", "interaction", "--format", "md", "--recursive"]);
    assert!(shown.contains("# interaction"), "{shown}");
    assert!(shown.contains("interaction/flow/start"), "{shown}");
    assert!(shown.contains("# 启动任务"), "{shown}");
    let flow_json = run(&["show", "interaction/flow/start", "--format", "json"]);
    assert!(
        flow_json.contains("\"display_name\":\"启动任务\""),
        "{flow_json}"
    );
    let help = run(&["help", "interaction"]);
    assert!(help.contains("交互空间"), "{help}");
}

#[test]
fn interaction_surfaces_and_flow_directory_round_trip() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&[
        "create",
        "requirement-system",
        "--name",
        "platform",
        "--display-name",
        "平台",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "platform",
        "--requirement-system",
        "requirement/system/platform",
        "--medium",
        "ui",
    ]);
    run(&[
        "create",
        "interaction-page",
        "--parent",
        "interaction/system/platform",
        "--name",
        "home",
        "--display-name",
        "首页",
        "--position",
        "显示首页",
    ]);
    run(&[
        "create",
        "interaction-button",
        "--parent",
        "interaction/system/platform/page/home",
        "--name",
        "save",
        "--display-name",
        "保存",
        "--position",
        "保存",
        "--text",
        "保存",
    ]);
    run(&[
        "create",
        "interaction-panel",
        "--parent",
        "interaction/system/platform/page/home",
        "--name",
        "filters",
        "--display-name",
        "筛选",
        "--position",
        "筛选任务",
    ]);
    run(&[
        "create",
        "interaction-dialog",
        "--parent",
        "interaction/system/platform",
        "--name",
        "confirm",
        "--display-name",
        "确认",
        "--position",
        "确认操作",
        "--modal",
        "false",
    ]);
    run(&[
        "create",
        "interaction-menu",
        "--parent",
        "interaction/system/platform/page/home",
        "--name",
        "actions",
        "--display-name",
        "更多操作",
        "--position",
        "更多操作",
    ]);
    run(&[
        "create",
        "interaction-notification",
        "--parent",
        "interaction/system/platform/page/home",
        "--name",
        "saved",
        "--display-name",
        "保存成功",
        "--position",
        "保存成功",
    ]);
    run(&[
        "create",
        "interaction-tooltip",
        "--parent",
        "interaction/system/platform/page/home",
        "--name",
        "save-hint",
        "--display-name",
        "保存提示",
        "--position",
        "保存提示",
        "--anchor",
        "interaction/system/platform/page/home/element/save",
    ]);
    run(&[
        "create",
        "interaction-flow-directory",
        "--parent",
        "interaction/flow",
        "--name",
        "task",
    ]);
    run(&[
        "update",
        "interaction/system/platform",
        "--entry",
        "interaction/system/platform/page/home",
    ]);

    let diagnostics = run(&["check", "interaction"]);
    assert!(diagnostics.trim().is_empty(), "{diagnostics}");

    let page = run(&["show", "interaction/system/platform/page/home"]);
    assert!(page.contains("filters"), "{page}");
    let menu = run(&["show", "interaction/system/platform/page/home/menu/actions"]);
    assert!(menu.contains("更多操作"), "{menu}");
    let dialog = run(&["show", "interaction/system/platform/dialog/confirm"]);
    assert!(dialog.contains("\"modal\":false"), "{dialog}");
    let tooltip = run(&[
        "show",
        "interaction/system/platform/page/home/tooltip/save-hint",
    ]);
    assert!(tooltip.contains("\"anchor\":"), "{tooltip}");
    let directory = run(&["show", "interaction/flow/task"]);
    assert!(
        directory.contains("InteractionFlowDirectory"),
        "{directory}"
    );
}

#[test]
fn interaction_cli_elements_use_hierarchical_qnames() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&[
        "create",
        "requirement-system",
        "--name",
        "cli",
        "--display-name",
        "CLI",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "cli",
        "--requirement-system",
        "requirement/system/cli",
        "--medium",
        "cli",
    ]);
    run(&[
        "create",
        "interaction-command",
        "--parent",
        "interaction/system/cli",
        "--name",
        "issue",
        "--display-name",
        "Issue",
        "--position",
        "管理 Issue",
    ]);
    run(&[
        "create",
        "interaction-command",
        "--parent",
        "interaction/system/cli/command/issue",
        "--name",
        "list",
        "--display-name",
        "列出 Issue",
        "--position",
        "列出 Issue",
    ]);
    run(&[
        "create",
        "interaction-mode",
        "--parent",
        "interaction/system/cli",
        "--name",
        "shell",
        "--display-name",
        "Shell",
        "--position",
        "交互式命令行",
        "--prompt-text",
        "foundry> ",
    ]);
    run(&[
        "update",
        "interaction/system/cli",
        "--entry",
        "interaction/system/cli/command/issue",
    ]);

    let diagnostics = run(&["check", "interaction"]);
    assert!(diagnostics.trim().is_empty(), "{diagnostics}");
    let parent = run(&["show", "interaction/system/cli/command/issue"]);
    assert!(
        parent.contains("interaction/system/cli/command/issue/list"),
        "{parent}"
    );
    let child = run(&["show", "interaction/system/cli/command/issue/list"]);
    assert!(
        child.contains("parent: interaction/system/cli/command/issue"),
        "{child}"
    );
    let mode = run(&["show", "interaction/system/cli/mode/shell"]);
    assert!(mode.contains("prompt_text"), "{mode}");
}

#[test]
fn uploads_and_downloads_ui_mockup_images() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    let png = b"\x89PNG\r\n\x1a\nmockup".to_vec();
    let source = temp.path().join("mockup.png");
    fs::write(&source, &png).unwrap();

    run(&[
        "create",
        "requirement-system",
        "--name",
        "app",
        "--display-name",
        "App",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "app",
        "--requirement-system",
        "requirement/system/app",
        "--medium",
        "ui",
    ]);
    run(&[
        "create",
        "interaction-page",
        "--parent",
        "interaction/system/app",
        "--name",
        "home",
        "--display-name",
        "首页",
        "--position",
        "首页",
    ]);
    run(&[
        "create",
        "interaction-button",
        "--parent",
        "interaction/system/app/page/home",
        "--name",
        "start",
        "--display-name",
        "启动",
        "--position",
        "启动",
        "--text",
        "启动",
    ]);

    let before = check(
        temp.path(),
        &["check", "interaction", "--require-ui-mockups"],
    );
    assert!(before.contains("ui_mockups: missing"), "{before}");
    // Without a space the flag widens the default check to the interaction space, instead of
    // being accepted and ignored.
    let widened = check(temp.path(), &["check", "--require-ui-mockups"]);
    assert!(widened.contains("ui_mockups: missing"), "{widened}");

    let page = run(&[
        "upload",
        "interaction/system/app/page/home",
        "--field",
        "ui-mockups",
        "--title",
        "默认",
        "--file",
        source.to_str().unwrap(),
    ]);
    let lines = page.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2, "{page}");
    let page_image = lines[1].to_owned();
    let button = run(&[
        "upload",
        "interaction/system/app/page/home/element/start",
        "--field",
        "ui-mockups",
        "--title",
        "默认",
        "--file",
        source.to_str().unwrap(),
    ]);
    let button_image = button.lines().nth(1).unwrap().to_owned();

    let after = check(
        temp.path(),
        &["check", "interaction", "--require-ui-mockups"],
    );
    assert!(!after.contains("ui_mockups: missing"), "{after}");

    let md = run(&[
        "show",
        "interaction/system/app/page/home",
        "--format",
        "md",
        "--recursive",
        "--with-qname",
    ]);
    assert!(md.contains(&page_image), "{md}");
    assert!(md.contains("image:"), "{md}");

    let downloaded = temp.path().join("downloaded.png");
    run(&[
        "download",
        &button_image,
        "--file",
        downloaded.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(&downloaded).unwrap(), png);
}

#[test]
fn batch_array_creates_updates_and_deletes() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let plan = temp.path().join("plan.json");
    fs::write(
        &plan,
        r#"[
  {"op":"create","kind":"requirement-system","name":"platform","display_name":"平台","children":[
    {"kind":"requirement-module","name":"a","display_name":"A"},
    {"kind":"requirement-module","name":"b","display_name":"B"},
    {"kind":"requirement-module","name":"c","display_name":"C","at":"requirement/system/platform/a"}
  ]},
  {"op":"update","qname":"requirement/system/platform","display_name":"平台2"},
  {"op":"delete","qname":"requirement/system/platform/b"}
]"#,
    )
    .unwrap();

    let applied = arche()
        .current_dir(temp.path())
        .args(["batch", "--json", plan.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(applied.status.success(), "{applied:?}");
    assert!(
        String::from_utf8_lossy(&applied.stdout).contains("applied 3 batch entries"),
        "{applied:?}"
    );

    let system = arche()
        .current_dir(temp.path())
        .args(["show", "requirement/system/platform", "--format", "json"])
        .output()
        .unwrap();
    assert!(system.status.success(), "{system:?}");
    assert!(
        String::from_utf8_lossy(&system.stdout).contains("平台2"),
        "{system:?}"
    );

    for qname in [
        "requirement/system/platform/a",
        "requirement/system/platform/c",
    ] {
        let object = arche()
            .current_dir(temp.path())
            .args(["show", qname, "--format", "json"])
            .output()
            .unwrap();
        assert!(object.status.success(), "{qname}: {object:?}");
    }
    let deleted = arche()
        .current_dir(temp.path())
        .args(["show", "requirement/system/platform/b", "--format", "json"])
        .output()
        .unwrap();
    assert!(!deleted.status.success(), "{deleted:?}");
}

/// `REFSET` is part of the file-push protocol: the client sends the refs and then
/// `END`. Reading them happens before the maintenance lock is taken, because how
/// long the client takes is decided by the client, and the lock is what `arche gc`
/// queues on: a client that stops sending must not make collection wait.
#[test]
fn a_refset_that_never_ends_does_not_stop_a_collection_pass() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let head = fs::read_to_string(temp.path().join(".arche/refs/heads/main")).unwrap();
    let head = head.trim().to_owned();
    // An ordinary branch: `main` is protected, and what this test is about is the lock,
    // not the branch rule.
    let created = arche()
        .current_dir(temp.path())
        .args(["branch", "create", "other"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");

    let mut server = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());
    writeln!(stdin, "REFSET").unwrap();
    // One ref, then silence: the session does not reach `END`.
    writeln!(stdin, "other\t{head}\t{head}").unwrap();
    stdin.flush().unwrap();

    let mut collection = arche().current_dir(temp.path()).arg("gc").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = collection.try_wait().unwrap() {
            assert!(status.success(), "{status:?}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = collection.kill();
            let _ = collection.wait();
            panic!("gc waited for a refset that was still reading the client's refs");
        }
        thread::sleep(Duration::from_millis(25));
    }

    writeln!(stdin, "END").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "OK");
    drop(stdin);
    let _ = server.wait();
}

#[test]
fn a_ref_line_the_server_cannot_read_leaves_the_session_usable() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");
    let head = fs::read_to_string(temp.path().join(".arche/refs/heads/main")).unwrap();
    let head = head.trim().to_owned();

    let mut server = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());

    // A ref line that is not a ref path: the block is read to its `END` and the
    // line is refused, instead of the server going away in the middle of it.
    writeln!(stdin, "REFSET").unwrap();
    writeln!(stdin, "../outside\t{head}\t{head}").unwrap();
    writeln!(stdin, "END").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.starts_with("ERR"), "{line}");
    assert!(
        fs::read_to_string(temp.path().join(".arche/refs/heads/main"))
            .unwrap()
            .trim()
            == head,
        "a refused block moved a ref"
    );

    // The session is still there after the refusal.
    writeln!(stdin, "REFS").unwrap();
    stdin.flush().unwrap();
    let mut body = String::new();
    loop {
        let mut listed = String::new();
        stdout.read_line(&mut listed).unwrap();
        if listed.trim() == "END" {
            break;
        }
        body.push_str(&listed);
    }
    assert!(body.contains("main"), "{body}");

    // A line longer than the server takes is refused as well: the client does not
    // decide how much memory the block occupies.
    writeln!(stdin, "REFSET").unwrap();
    writeln!(stdin, "{}", "x".repeat(8192)).unwrap();
    writeln!(stdin, "END").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.starts_with("ERR"), "{line}");

    // And the session is still usable after that too.
    writeln!(stdin, "SOURCE").unwrap();
    stdin.flush().unwrap();
    let mut header = String::new();
    stdout.read_line(&mut header).unwrap();
    assert!(header.starts_with("OK"), "{header}");

    drop(stdin);
    let _ = server.wait();
}

#[test]
fn a_push_session_that_ends_before_its_refs_leaves_no_staging_area() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let mut server = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());

    let relative = format!("symbols/ab/cd/{}", "ab".repeat(32));
    let payload = b"a symbol";
    writeln!(stdin, "PUSH session-1").unwrap();
    writeln!(stdin, "PUT {relative} {}", payload.len()).unwrap();
    stdin.write_all(payload).unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "OK", "{line}");

    let incoming = temp.path().join(".arche/incoming");
    // The session's area and its lease: the area is what the records wait in and
    // the lease is what says the session still owns it.
    assert_eq!(fs::read_dir(&incoming).unwrap().count(), 2);

    // The client goes away without sending its refs: nothing makes the records
    // reachable, so the staging area has to go with the session.
    drop(stdin);
    let _ = server.wait();
    let left = fs::read_dir(&incoming)
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(
        left, 0,
        "the abandoned push session left its records behind"
    );
}

/// A stdio session has no request header to carry a bearer token in, so a token
/// configured for one could never be presented: the CLI refuses the combination instead
/// of accepting a policy that is silently not applied. `--admin` is the stdio side of the
/// same split - it is the identity of the process, not a credential of a request.
#[test]
fn a_stdio_server_refuses_a_token_it_could_not_apply() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    for flag in ["--token", "--admin-token"] {
        let refused = arche()
            .args(["serve", "--stdio", "--root"])
            .arg(temp.path())
            .args([flag, "secret"])
            .output()
            .unwrap();
        assert!(
            !refused.status.success(),
            "{flag} was accepted for a stdio session: {refused:?}"
        );
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("HTTP credentials"),
            "{flag}: {refused:?}"
        );
    }

    let refused = arche()
        .args(["serve", "--root"])
        .arg(temp.path())
        .arg("--admin")
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "--admin was accepted for an HTTP server: {refused:?}"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("stdio session's identity"),
        "{refused:?}"
    );
}

/// `--protect` names the whole set, not an addition to the default, and the server says
/// which set it is serving: a stdio session writes its identity and its protected branches
/// on stderr (stdout is the protocol). Otherwise "main is read-only" rests on a default the
/// operator can silently replace - or on a value that can never match a branch at all.
#[test]
fn a_stdio_server_says_which_branches_are_protected() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let started = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(temp.path())
        .args(["--protect", "release"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");
    let announced = String::from_utf8_lossy(&started.stderr);
    assert!(
        announced.contains("stdio session as client (protected branches: release)"),
        "the session did not say what it protects (and `main` was replaced, not added):\n{announced}"
    );

    let refused = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(temp.path())
        .args(["--protect", "release branch"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "a value that can never match a branch was accepted: {refused:?}"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("invalid protected branch name"),
        "{refused:?}"
    );
}

/// One `REFSET` block is one ref update, like the `PUT refs` and `BUNDLE` a push
/// uses: a block whose second ref is refused must not leave the first one moved,
/// because the client is told the block failed and has no way to learn which of
/// its refs the remote took.
#[test]
fn a_refset_block_moves_all_its_refs_or_none_of_them() {
    let temp = TempDir::new().unwrap();
    let run = |args: &[&str]| arche_in(temp.path(), args);
    arche().arg("init").arg(temp.path()).output().unwrap();
    let base = fs::read_to_string(temp.path().join(".arche/refs/heads/main"))
        .unwrap()
        .trim()
        .to_owned();
    run(&["create", "technical-system", "--name", "app"]);
    run(&["add", "-A"]);
    run(&["commit", "-m", "second", "--author", "tester"]);
    let tip = fs::read_to_string(temp.path().join(".arche/refs/heads/main"))
        .unwrap()
        .trim()
        .to_owned();
    assert_ne!(base, tip, "the second commit did not move the branch");
    // Two ordinary branches: `main` is protected, and what this test is about is the
    // transaction, not the branch rule.
    run(&["branch", "create", "other"]);
    run(&["branch", "create", "third"]);

    let mut server = arche()
        .args(["serve", "--stdio", "--root"])
        .arg(temp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());

    // The first ref would move `other` back to `base`; the second is stale, so the
    // block as a whole is refused.
    writeln!(stdin, "REFSET").unwrap();
    writeln!(stdin, "other\t{tip}\t{base}\t1").unwrap();
    writeln!(stdin, "third\t{base}\t{tip}").unwrap();
    writeln!(stdin, "END").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert!(line.starts_with("ERR"), "{line}");
    assert!(
        !line.contains("protected branch"),
        "the block was refused by the branch rule, not by the stale ref: {line}"
    );
    drop(stdin);
    let _ = server.wait();

    assert_eq!(
        fs::read_to_string(temp.path().join(".arche/refs/heads/other"))
            .unwrap()
            .trim(),
        tip,
        "a refused ref block moved the ref before the one that was refused"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join(".arche/refs/heads/third"))
            .unwrap()
            .trim(),
        tip,
        "the refused ref block moved its second ref"
    );
}

/// `comment clear` is not permanent: it writes a tombstone with the agent that
/// cleared it, and `comment restore` writes a newer state that takes it back. The
/// cleared comment is not in `list` in between, and the restored one is.
#[test]
fn a_cleared_comment_is_restored() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&["create", "technical-system", "--name", "app"]);
    run(&["comment", "add", "technical/app", "补充错误码"]);
    run(&[
        "comment",
        "clear",
        "technical/app",
        "--agent",
        "reviewer-agent",
    ]);
    assert!(
        !run(&["comment", "list"]).contains("补充错误码"),
        "a cleared comment is still listed"
    );
    // The tombstone is what a restore names, and an id is only useful if it can be
    // read after the clear - also when the clear arrived from another workspace and
    // this one never printed the comment. It also says who wrote it.
    let cleared = run(&["comment", "list", "--cleared"]);
    assert!(cleared.contains("补充错误码"), "{cleared}");
    assert!(cleared.contains("cleared\t"), "{cleared}");
    assert!(cleared.contains("cleared by reviewer-agent"), "{cleared}");
    assert!(
        !run(&["comment", "list", "--open", "--cleared"]).contains("补充错误码"),
        "a cleared comment was listed as one that still needs an answer"
    );

    let restored = run(&["comment", "restore", "1", "--agent", "developer-agent"]);
    assert!(restored.contains("restored 1"), "{restored}");
    let listed = run(&["comment", "list"]);
    assert!(
        listed.contains("补充错误码"),
        "a restored comment is not listed"
    );
    assert!(
        listed.contains("last written by developer-agent"),
        "{listed}"
    );
    assert!(
        !run(&["comment", "list", "--cleared"]).contains("cleared by reviewer-agent"),
        "a restored comment is still a tombstone"
    );
}

/// A Flow lives at `interaction/flow/...`, so nothing in its own qname says which
/// interaction system it describes. `arche check interaction` promises that every
/// element belongs to the Flow's system; without deriving the system from the
/// function it compared `None` with the element's system and reported nothing.
#[test]
fn a_flow_naming_another_systems_element_is_reported() {
    let temp = TempDir::new().unwrap();
    let init = arche().arg("init").arg(temp.path()).output().unwrap();
    assert!(init.status.success(), "{init:?}");

    let run = |args: &[&str]| arche_in(temp.path(), args);

    for system in ["platform", "admin"] {
        run(&[
            "create",
            "requirement-system",
            "--name",
            system,
            "--display-name",
            system,
        ]);
        run(&[
            "create",
            "interaction-system",
            "--name",
            system,
            "--requirement-system",
            &format!("requirement/system/{system}"),
            "--medium",
            "ui",
        ]);
        run(&[
            "create",
            "interaction-page",
            "--parent",
            &format!("interaction/system/{system}"),
            "--name",
            "home",
            "--display-name",
            "首页",
            "--position",
            "显示首页",
        ]);
        run(&[
            "update",
            &format!("interaction/system/{system}"),
            "--entry",
            &format!("interaction/system/{system}/page/home"),
        ]);
    }
    run(&[
        "create",
        "requirement-module",
        "--parent",
        "requirement/system/platform",
        "--name",
        "task",
        "--display-name",
        "任务",
    ]);
    run(&[
        "create",
        "requirement-function",
        "--parent",
        "requirement/system/platform/task",
        "--name",
        "start",
        "--display-name",
        "启动",
        "--type",
        "operation",
    ]);
    run(&[
        "create",
        "interaction-flow",
        "--parent",
        "interaction/flow",
        "--function",
        "requirement/system/platform/task/start",
        "--description",
        "用户点击平台首页。",
    ]);
    // The functional system `task` is realised by the `platform` system, so a Flow
    // of `task` describes `platform`; this one names an element of `admin`.
    run(&[
        "update",
        "interaction/flow/start",
        "--element",
        "interaction/system/admin/page/home",
    ]);

    let reported = check(temp.path(), &["check", "interaction"]);
    assert!(
        reported.contains("interaction/flow/start.elements")
            && reported.contains("interaction/system/admin"),
        "a cross-system element was accepted: {reported}"
    );
}

/// The repeated interaction flags are whole-table replacements, not appends.
///
/// A case that changes one entry without repeating the others must lose them: the help
/// pages say so, and this is the running evidence that the implementation still does it.
#[test]
fn repeated_interaction_flags_replace_the_whole_list() {
    let temp = initialized_repo();
    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&[
        "create",
        "requirement-system",
        "--name",
        "platform",
        "--display-name",
        "平台",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "platform",
        "--requirement-system",
        "requirement/system/platform",
        "--medium",
        "ui",
    ]);
    let page = "interaction/system/platform/page/home";
    run(&[
        "create",
        "interaction-page",
        "--parent",
        "interaction/system/platform",
        "--name",
        "home",
        "--display-name",
        "首页",
        "--position",
        "显示首页",
    ]);
    run(&["update", "interaction/system/platform", "--entry", page]);

    let table = format!("{page}/element/tasks");
    run(&[
        "create",
        "interaction-table",
        "--parent",
        page,
        "--name",
        "tasks",
        "--display-name",
        "任务表格",
        "--position",
        "展示任务",
        "--column",
        "任务",
        "--column",
        "状态",
        "--column",
        "执行者",
        "--data-description",
        "当前项目的任务。",
    ]);
    run(&["update", &table, "--column", "任务", "--column", "状态"]);
    let shown = run(&["show", &table, "--format", "json"]);
    assert!(
        shown.contains(r#"\"columns\":[\"任务\",\"状态\"]"#),
        "{shown}"
    );
    assert!(!shown.contains("执行者"), "{shown}");

    let editor = format!("{page}/element/notes");
    run(&[
        "create",
        "interaction-rich-text-editor",
        "--parent",
        page,
        "--name",
        "notes",
        "--display-name",
        "任务说明富文本编辑器",
        "--position",
        "编辑任务说明",
        "--label",
        "任务说明",
        "--toolbar",
        "bold",
        "--toolbar",
        "italic",
        "--toolbar",
        "link",
    ]);
    run(&["update", &editor, "--toolbar", "bold"]);
    let shown = run(&["show", &editor, "--format", "json"]);
    assert!(shown.contains(r#"\"toolbar\":[\"bold\"]"#), "{shown}");
    assert!(!shown.contains("italic"), "{shown}");

    let menu = format!("{page}/menu/actions");
    run(&[
        "create",
        "interaction-menu",
        "--parent",
        page,
        "--name",
        "actions",
        "--display-name",
        "更多操作菜单",
        "--position",
        "打开操作",
        "--note",
        "快捷键 Ctrl+K",
        "--note",
        "空列表时不显示",
    ]);
    run(&["update", &menu, "--note", "新增说明"]);
    let shown = run(&["show", &menu, "--format", "json"]);
    assert!(shown.contains(r#""notes":"新增说明""#), "{shown}");
    assert!(!shown.contains("快捷键"), "{shown}");
}

/// `--command` on a mode replaces the whole command table.
#[test]
fn a_mode_update_replaces_the_whole_command_table() {
    let temp = initialized_repo();
    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&[
        "create",
        "requirement-system",
        "--name",
        "cli",
        "--display-name",
        "CLI",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "cli",
        "--requirement-system",
        "requirement/system/cli",
        "--medium",
        "cli",
    ]);
    for name in ["task", "issue"] {
        run(&[
            "create",
            "interaction-command",
            "--parent",
            "interaction/system/cli",
            "--name",
            name,
            "--display-name",
            name,
            "--position",
            "管理对象",
        ]);
    }
    let mode = "interaction/system/cli/mode/shell";
    run(&[
        "create",
        "interaction-mode",
        "--parent",
        "interaction/system/cli",
        "--name",
        "shell",
        "--display-name",
        "Shell 模式",
        "--position",
        "持续接受命令",
        "--prompt-text",
        "foundry> ",
        "--command",
        "interaction/system/cli/command/task",
        "--command",
        "interaction/system/cli/command/issue",
    ]);

    run(&[
        "update",
        mode,
        "--command",
        "interaction/system/cli/command/task",
    ]);
    let shown = run(&["show", mode, "--format", "json"]);
    assert!(
        shown.contains(r#"\"commands\":[\"interaction/system/cli/command/task\"]"#),
        "{shown}"
    );
    assert!(!shown.contains("command/issue"), "{shown}");
}

/// Every interaction element page's create -> check -> show path, including the
/// `.../element/` naming under a tooltip parent.
#[test]
fn interaction_element_kinds_create_check_and_show() {
    let temp = initialized_repo();
    let run = |args: &[&str]| arche_in(temp.path(), args);

    run(&[
        "create",
        "requirement-system",
        "--name",
        "platform",
        "--display-name",
        "平台",
    ]);
    run(&[
        "create",
        "interaction-system",
        "--name",
        "platform",
        "--requirement-system",
        "requirement/system/platform",
        "--medium",
        "ui",
    ]);
    let page = "interaction/system/platform/page/home";
    run(&[
        "create",
        "interaction-page",
        "--parent",
        "interaction/system/platform",
        "--name",
        "home",
        "--display-name",
        "首页",
        "--position",
        "显示首页",
    ]);
    run(&["update", "interaction/system/platform", "--entry", page]);

    let button = format!("{page}/element/save");
    run(&[
        "create",
        "interaction-button",
        "--parent",
        page,
        "--name",
        "save",
        "--display-name",
        "保存按钮",
        "--position",
        "保存表单",
        "--text",
        "保存",
    ]);
    let tooltip = format!("{page}/tooltip/save-hint");
    run(&[
        "create",
        "interaction-tooltip",
        "--parent",
        page,
        "--name",
        "save-hint",
        "--display-name",
        "保存提示",
        "--position",
        "说明保存的含义",
        "--anchor",
        &button,
    ]);

    // Each object is created without its own required field, so the check below has one
    // diagnostic per kind to report.
    let avatar = format!("{page}/element/avatar");
    run(&[
        "create",
        "interaction-avatar",
        "--parent",
        page,
        "--name",
        "avatar",
        "--display-name",
        "当前用户头像",
    ]);
    let badge = format!("{page}/element/unread");
    run(&[
        "create",
        "interaction-badge",
        "--parent",
        page,
        "--name",
        "unread",
        "--display-name",
        "未读徽标",
    ]);
    let chart = format!("{page}/element/releases");
    run(&[
        "create",
        "interaction-chart",
        "--parent",
        page,
        "--name",
        "releases",
        "--display-name",
        "发布次数折线图",
    ]);
    let checkbox = format!("{page}/element/terms");
    run(&[
        "create",
        "interaction-checkbox",
        "--parent",
        page,
        "--name",
        "terms",
        "--display-name",
        "服务条款同意复选框",
    ]);
    let link = format!("{page}/element/details");
    run(&[
        "create",
        "interaction-link",
        "--parent",
        page,
        "--name",
        "details",
        "--display-name",
        "查看详情链接",
    ]);
    // `--page-size 0` is accepted and written, and the check reads it as "not set".
    let pagination = format!("{page}/element/pages");
    run(&[
        "create",
        "interaction-pagination",
        "--parent",
        page,
        "--name",
        "pages",
        "--display-name",
        "任务分页器",
        "--position",
        "翻页",
        "--page-size",
        "0",
    ]);
    // A tooltip host names its child under `.../element/` as well.
    let tooltip_link = format!("{tooltip}/element/details");
    run(&[
        "create",
        "interaction-link",
        "--parent",
        &tooltip,
        "--name",
        "details",
        "--display-name",
        "查看详情链接",
        "--position",
        "打开提示中的详情",
        "--text",
        "查看详情",
    ]);

    let diagnostics = check(temp.path(), &["check", "interaction"]);
    for expected in [
        "avatar.position: must not be empty",
        "unread.properties.text: missing for kind badge",
        "releases.properties.chart_type: missing for kind chart",
        "terms.properties.label: missing for kind checkbox",
        "details.properties.text: missing for kind link",
        "pages.properties.page_size: missing for kind pagination",
    ] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }

    let updates: [(&str, &[&str]); 6] = [
        (avatar.as_str(), &["--position", "显示当前用户头像"]),
        (
            badge.as_str(),
            &["--position", "显示未读数", "--text", "未读"],
        ),
        (
            chart.as_str(),
            &[
                "--position",
                "按周展示发布次数",
                "--chart-type",
                "line",
                "--data-description",
                "每周发布次数。",
            ],
        ),
        (
            checkbox.as_str(),
            &[
                "--position",
                "确认已阅读条款",
                "--label",
                "我已阅读并同意服务条款",
            ],
        ),
        (
            link.as_str(),
            &["--position", "打开详情", "--text", "查看详情"],
        ),
        (pagination.as_str(), &["--page-size", "20"]),
    ];
    for (qname, flags) in updates {
        let mut args = vec!["update", qname];
        args.extend_from_slice(flags);
        run(&args);
    }

    let diagnostics = check(temp.path(), &["check", "interaction"]);
    assert!(diagnostics.trim().is_empty(), "{diagnostics}");

    for (qname, expected) in [
        (&avatar, "显示当前用户头像"),
        (&badge, "未读"),
        (&chart, "每周发布次数"),
        (&checkbox, "我已阅读并同意服务条款"),
        (&link, "查看详情"),
        (
            &tooltip_link,
            "interaction/system/platform/page/home/tooltip/save-hint/element/details",
        ),
    ] {
        let shown = run(&["show", qname, "--format", "json"]);
        assert!(shown.contains(expected), "{qname}: {shown}");
    }
}

/// The two SSH wrappers decide what a key can open, and the clone/push case above skips
/// them (its `ssh` shim runs `serve --stdio` directly). These cases run the shipped
/// scripts, so the refusal statuses and the forced-command line the host relies on are
/// exercised where they are produced.
#[test]
fn ssh_wrappers_refuse_foreign_repositories_and_carry_the_admin_mode() {
    let deploy = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    let stdio = deploy.join("foundry-arche-stdio");
    let authorized_keys = deploy.join("foundry-arche-authorized-keys");
    let temp = TempDir::new().unwrap();
    let repos = temp.path().join("repos");
    fs::create_dir_all(repos.join("project/.arche")).unwrap();
    fs::create_dir_all(repos.join("empty")).unwrap();

    let stdio_run = |allowed: &str, command_line: &str| {
        Command::new("sh")
            .arg(&stdio)
            .arg(&repos)
            .arg(allowed)
            .env("SSH_ORIGINAL_COMMAND", command_line)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let permitted = stdio_run(
        "project",
        &format!(
            "arche serve --stdio --root {}",
            repos.join("project").display()
        ),
    );
    // The wrapper starts `/usr/local/bin/arche`, which the test host does not have; the
    // status still proves the repository checks were passed rather than refused.
    assert!(
        !matches!(permitted.status.code(), Some(64 | 77 | 78)),
        "{permitted:?}"
    );

    let refused = stdio_run(
        "project",
        &format!(
            "arche serve --stdio --root {}",
            repos.join("empty").display()
        ),
    );
    assert_eq!(refused.status.code(), Some(77), "{refused:?}");

    let not_a_repository = stdio_run(
        "empty",
        &format!(
            "arche serve --stdio --root {}",
            repos.join("empty").display()
        ),
    );
    assert_eq!(
        not_a_repository.status.code(),
        Some(78),
        "{not_a_repository:?}"
    );

    let unsupported = stdio_run("project", "arche serve --stdio");
    assert_eq!(unsupported.status.code(), Some(64), "{unsupported:?}");

    let config = temp.path().join("config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("repos-root"), format!("{}\n", repos.display())).unwrap();
    fs::write(
        config.join("keys"),
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBexample project admin\n\
         ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICexample project\n",
    )
    .unwrap();
    let key_line = |key: &str| {
        Command::new("sh")
            .arg(&authorized_keys)
            .args(["foundry-arche", "ssh-ed25519", key])
            .env("ARCHE_CONFIG_DIR", &config)
            .env_remove("ARCHE_KEY_MAP")
            .env_remove("ARCHE_REPOS_ROOT")
            .output()
            .unwrap()
    };

    let admin = key_line("AAAAC3NzaC1lZDI1NTE5AAAAIBexample");
    assert!(admin.status.success(), "{admin:?}");
    let admin_line = String::from_utf8(admin.stdout).unwrap();
    assert!(
        admin_line.contains(r#"command="/usr/local/bin/foundry-arche-stdio"#),
        "{admin_line}"
    );
    assert!(admin_line.contains("'project' admin\""), "{admin_line}");
    assert_eq!(admin_line.lines().count(), 1, "{admin_line}");

    let client = key_line("AAAAC3NzaC1lZDI1NTE5AAAAICexample");
    assert!(client.status.success(), "{client:?}");
    let client_line = String::from_utf8(client.stdout).unwrap();
    assert!(client_line.contains(r#"'project'""#), "{client_line}");
    assert!(!client_line.contains("'project' admin"), "{client_line}");
}
