use super::{invoke, json, validate, workspace};
use std::fs;

#[test]
fn regular_expressions_are_opt_in_line_scoped_and_paginated() {
    let (dir, context) = workspace();
    fs::write(
        dir.path().join("code.rs"),
        "fn Foo() {}\nfn bar() {}\nfn foo2() {}\n",
    )
    .unwrap();
    fs::write(dir.path().join("skip.txt"), "fn bar() {}\n").unwrap();
    let mut args = json!({"pattern":r"^fn\s+(foo|bar)\b","file_glob":"*.rs"});
    let literal = invoke("search_files", &args, &context).unwrap();
    assert_eq!(literal["matches"], json!([]));
    args["regex"] = json!(true);
    let result = invoke("search_files", &args, &context).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
    assert_eq!(result["matches"][0]["line"], 2);
    args["case_sensitive"] = json!(false);
    args["limit"] = json!(1);
    let first = invoke("search_files", &args, &context).unwrap();
    assert_eq!(first["matches"][0]["line"], 1);
    assert_eq!(first["truncated"], true);
    args["offset"] = json!(1);
    let next = invoke("search_files", &args, &context).unwrap();
    assert_eq!(next["matches"][0]["line"], 2);
    assert_eq!(next["truncated"], false);
}

#[test]
fn malformed_or_oversized_expressions_fail_before_execution() {
    let (_dir, context) = workspace();
    for args in [
        json!({"pattern":"[","regex":true}),
        json!({"pattern":"a{10000000}","regex":true}),
        json!({"pattern":"x","regex":"true"}),
        json!({"pattern":"x","regex":true,"target":"files"}),
    ] {
        assert!(validate("search_files", &args, &context).is_err(), "{args}");
    }
    let schema = crate::tools::tool_spec("search_files").unwrap();
    let props = &schema["parameters"]["properties"];
    assert_eq!(props["regex"]["default"], false);
    assert_eq!(props["respect_gitignore"]["default"], true);
}

#[test]
fn nested_rules_override_parent_files_without_leaking_into_siblings() {
    let (dir, context) = workspace();
    let root = dir.path();
    fs::write(root.join(".gitignore"), "*.tmp\n/cache/\n").unwrap();
    for name in ["a", "b", "cache"] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(root.join(name).join("keep.tmp"), "hit\n").unwrap();
        fs::write(root.join(name).join("skip.rs"), "hit\n").unwrap();
    }
    fs::write(root.join("a/.gitignore"), "!keep.tmp\n/skip.rs\n").unwrap();
    let mut args = json!({"pattern":"hit"});
    let result = invoke("search_files", &args, &context).unwrap();
    let matches = result["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 2, "{result}");
    assert!(matches[0]["path"].as_str().unwrap().ends_with("a/keep.tmp"));
    assert!(matches[1]["path"].as_str().unwrap().ends_with("b/skip.rs"));
    for path in ["cache", "cache/skip.rs", "b/keep.tmp", "a/skip.rs"] {
        args["path"] = json!(path);
        assert_eq!(
            invoke("search_files", &args, &context).unwrap()["matches"],
            json!([]),
            "{path}"
        );
    }
    args["path"] = json!("a");
    let nested = invoke("search_files", &args, &context).unwrap();
    assert_eq!(nested["matches"][0]["path"], "a/keep.tmp");
    let files = json!({"pattern":"*.tmp","target":"files"});
    assert_eq!(
        invoke("search_files", &files, &context).unwrap()["matches"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    args["path"] = json!(".");
    args["respect_gitignore"] = json!(false);
    let all = invoke("search_files", &args, &context).unwrap();
    assert_eq!(all["matches"].as_array().unwrap().len(), 6);
}

#[test]
fn ignored_directory_rules_are_bounded_and_do_not_affect_explicit_reads() {
    let (dir, context) = workspace();
    fs::write(dir.path().join(".gitignore"), "a\n".repeat(2049)).unwrap();
    fs::write(dir.path().join("a"), "hello").unwrap();
    assert!(invoke("search_files", &json!({"pattern":"hello"}), &context).is_err());
    assert!(invoke("read_file", &json!({"path":"a"}), &context).is_ok());
}

#[cfg(unix)]
#[test]
fn ignore_files_never_follow_symlinks() {
    let (dir, context) = workspace();
    let external = tempfile::tempdir().unwrap();
    fs::write(external.path().join("rules"), "*").unwrap();
    std::os::unix::fs::symlink(external.path().join("rules"), dir.path().join(".gitignore"))
        .unwrap();
    fs::write(dir.path().join("keep"), "found").unwrap();
    let result = invoke("search_files", &json!({"pattern":"found"}), &context).unwrap();
    assert_eq!(result["matches"].as_array().unwrap().len(), 1);
}
