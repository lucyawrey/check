use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh folder holding `files`, each a path and its text.
fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("test command {name}"));
    let _ = fs::remove_dir_all(&dir);
    for (path, text) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    dir
}

fn check_test(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_check"))
        .arg("test")
        .arg(path)
        .output()
        .expect("run check test")
}

fn last_line(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.lines().last().unwrap_or_default().to_string()
}

#[test]
fn a_failing_test_function_fails_check_test() {
    let dir = folder(
        "failing",
        &[(
            "a.check",
            "test func passes() { expect(1, 1) }\ntest func fails() { expect(1, 2) }",
        )],
    );
    let output = check_test(&dir.join("a.check"));
    assert!(!output.status.success());
    assert_eq!(last_line(&output), "1 passed, 1 failed, 0 skipped");
}

#[test]
fn a_folder_runs_each_files_tests_once_and_its_program_tests() {
    let dir = folder(
        "folder",
        &[
            (
                "lib.check",
                "func triple(n: Int) -> Int { n * 3 }\ntest func triples() { expect(triple(2), 6) }",
            ),
            (
                "main.check",
                "import \"./\"\ntest func inMain() { expect(triple(1), 3) }\nprint(triple(3))",
            ),
            (
                "other.check",
                "import \"./\"\ntest func inOther() { expect(triple(0), 0) }\nprint(triple(4))",
            ),
            ("hello/main.check", "print(\"hi\")"),
            ("hello/expected.txt", "hi\n"),
        ],
    );
    let output = check_test(&dir);
    assert!(output.status.success());
    assert_eq!(last_line(&output), "4 passed, 0 failed, 0 skipped");
}
