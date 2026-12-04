use super::*;

/// A child that its parent cannot hold has to be refused *before* it is written.
///
/// `append_to_list` runs after `save_object`, and a failed edit is not published: the record
/// stayed in `objects/` with nothing referencing it (only `gc` reclaims it) and the command
/// answered with a message about a missing list field instead of the parent.
#[test]
fn a_method_is_refused_by_a_parent_without_a_method_list() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();

    let error = repo
        .create_technical_method("technical/app", "run()")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("technical/app") && error.contains("cannot contain a method"),
        "{error}"
    );
    assert!(
        repo.find_by_qname("technical/app/run()").is_err(),
        "the refused method is still in the repository"
    );
}

#[test]
fn a_part_is_refused_by_a_parent_without_a_parts_list() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_namespace("technical", "app").unwrap();
    let (class, _) = repo
        .create_technical_class(None, Some("technical/namespace/app"), "Foo")
        .unwrap();
    let class_qname = repo.resolve(class).unwrap();
    let (inner, _) = repo
        .create_technical_struct(Some(&class_qname), None, "Inner")
        .unwrap();
    let struct_qname = repo.resolve(inner).unwrap();

    // Only a class has a `parts` list; a struct nested in one is not a container for parts.
    let error = repo
        .create_technical_part(&struct_qname, "src/lib.rs:1-2")
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot contain a part"), "{error}");
    let error = repo
        .create_technical_part("technical/namespace/app", "src/lib.rs:1-2")
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot contain a part"), "{error}");
}

#[test]
fn a_code_type_is_refused_by_a_parent_without_a_types_list() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();

    let error = repo
        .create_technical_class(Some("technical/app"), None, "Foo")
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot contain a code type"), "{error}");
    assert!(repo.find_by_qname("technical/app/Foo").is_err());
}

/// A function is a direct member of its namespace, in `entities` - the list `code_type_owner`
/// uses for every other code type. Written into `children` (the list of *sub* namespaces) a
/// reader walking the namespace tree descended into a function, and one enumerating the
/// namespace's members never found it.
#[test]
fn a_function_is_listed_as_a_namespace_entity() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_namespace("technical", "app").unwrap();
    let (function, _) = repo
        .create_technical_function("technical/namespace/app", "load")
        .unwrap();
    let function_qname = repo.resolve(function).unwrap();

    let (_, object) = repo.show_qname("technical/namespace/app").unwrap();
    let names = |field: &str| {
        let PropertyValue::ObjectRef(list_hash) = object.get_property(field).unwrap() else {
            panic!("{field} is not a list");
        };
        if list_hash.is_zero() {
            return Vec::new();
        }
        let Object::ObjectList(list) = repo.read(list_hash).unwrap() else {
            panic!("{field} is not an object list");
        };
        list.items
            .iter()
            .map(|hash| repo.resolve(repo.read(*hash).unwrap().qname()).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("entities"), vec![function_qname]);
    assert!(names("children").is_empty());
}

#[test]
fn a_function_is_refused_by_a_container_that_is_not_a_namespace() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();

    let error = repo
        .create_technical_function("technical/app", "load")
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a technical namespace"), "{error}");
    assert!(repo.find_by_qname("technical/app/load").is_err());
}

/// A flow's system is the requirement system of its function, so the function has to be one:
/// a technical object answered `arche check interaction` with `not a RequirementFunction` and
/// silenced that check's "elements belong to this system" half in the meantime.
#[test]
fn a_flow_is_refused_by_a_function_that_is_not_a_requirement_function() {
    let temp = TempDir::new().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    repo.create_technical_system("app").unwrap();
    repo.create_requirement_system("platform").unwrap();
    repo.create_interaction_system("platform", "requirement/system/platform", 1)
        .unwrap();

    let error = repo
        .create_interaction_flow("interaction/flow", "technical/app", "opens")
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a requirement function"), "{error}");
    assert!(repo.find_by_qname("interaction/flow/app").is_err());
}
