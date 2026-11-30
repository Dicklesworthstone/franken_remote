//! Exercise the actual portable native callback/custody helper. This is not
//! evidence of Metal execution, `AppKit` behavior, or physical presentation.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::{env, fs, path::Path, process::Command, time::SystemTime};

#[test]
fn original_macos_presentation_owner_fences_submission_and_preserves_custody() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("test clock")
        .as_nanos();
    let temporary = env::temp_dir().join(format!(
        "fr-macos-presentation-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir(&temporary).expect("create isolated C test output");
    let executable = temporary.join("macos-presentation");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/macos_presentation.c");
    let compiled = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic"])
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("portable C compiler");
    assert!(
        compiled.status.success(),
        "C presentation regression did not compile:\n{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let ran = Command::new(executable)
        .output()
        .expect("run C presentation regression");
    assert!(
        ran.status.success(),
        "C presentation regression failed:\n{}\n{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
}
