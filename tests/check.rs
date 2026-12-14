use super::*;

pub(super) fn check_files(root: &Path) {
    let check = || {
        let mut cmd = command(root);
        cmd.arg("check");
        cmd
    };
    assert!(output(check().arg("--help"), true).contains("one-based"));
    for args in [vec![], vec![LIB, "--unknown"], vec![LIB; 17]] {
        assert!(output(check().args(args), false).contains("usage:"));
    }

    write(root, "pull", "");
    write(root, "observe", "");
    write(root, "other file.rs", "fn g() {}");
    let mut m = Agent::new(root);
    assert_eq!(m.read(LIB), BODY);
    write(root, "record", "");
    write(base(root), "outside.rs", BODY);
    m.error(
        "diagnostics",
        json!({"path":LIB, "changed":[LIB, "../outside.rs"]}),
        "outside project root",
    );
    m.error(
        "diagnostics",
        json!({"path":LIB, "changed":vec![LIB; 17]}),
        "up to 16",
    );
    let warn = output(check().arg(LIB), true);
    assert!(warn.contains("lib.rs:1:1 warning existing"), "{warn}");
    assert!(warn.contains("checked 1/1, errors 0, warnings 1"), "{warn}");
    assert!(!root.join("watched").exists());

    // A server failure must be explicit and must not hide a later file's errors.
    write(root, "baseline-error", "");
    let result = check().args([LIB, "other file.rs"]).output().unwrap();
    assert!(!result.status.success());
    let out = String::from_utf8(result.stdout).unwrap();
    let err = String::from_utf8(result.stderr).unwrap();
    assert!(err.contains("lib.rs: diagnostics unavailable"), "{err}");
    assert!(err.contains("diagnostics failed"), "{err}");
    assert!(err.contains("checked 1/2, errors 1, warnings 1"), "{err}");
    assert!(
        out.contains("other file.rs:1:4 error missing value"),
        "{out}"
    );
    let watched: Value = serde_json::from_slice(&fs::read(root.join("watched")).unwrap()).unwrap();
    assert_eq!(
        watched,
        json!([{"uri":uri(root),"type":2},{"uri":file_uri(&root.join("other file.rs")),"type":2}])
    );
    assert!(output(check().arg(LIB), false).contains("checked 0/1"));

    fs::remove_file(root.join("baseline-error")).unwrap();
    fs::remove_file(root.join("watched")).unwrap();
    let mut e = editor(root);
    write(root, LIB, "fn bad() {}");
    write(root, "other file.rs", BODY);
    let live = output(check().args([LIB, "other file.rs"]), true);
    assert!(live.contains("checked 2/2, errors 0"), "{live}");
    assert_eq!(e.status()["doc"]["text"], BODY);
    assert!(!root.join("watched").exists());
}

pub(super) fn check_push(root: &Path) {
    write(root, "push", "");
    write(root, "late-clear", "");
    // Keep the broker alive between checks and edit the file outside MCP.
    let mut m = Agent::new(root);
    assert_eq!(m.read(LIB), BODY);
    assert!(output(command(root).args(["check", LIB]), true).contains("warning existing"));
    write(root, LIB, "fn bad() {}");
    let result = command(root).args(["check", LIB]).output().unwrap();
    assert!(!result.status.success());
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("lib.rs:1:4 error missing value"), "{out}");
    assert_eq!(fs::read_to_string(root.join(LIB)).unwrap(), "fn bad() {}");
}
