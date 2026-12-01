//! Exercise the actual process-shared observation fence without X11/FFmpeg SDKs.
//! This proves final-consumer authority checks, not physical presentation.
#![cfg(target_os = "linux")]

use std::{env, fs, path::Path, process::Command, time::SystemTime};

#[test]
fn original_linux_observation_fences_exec_children_without_a_session_turn() {
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("test clock")
        .as_nanos();
    let temporary = env::temp_dir().join(format!(
        "fr-linux-observation-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir(&temporary).expect("create isolated C test output");
    let executable = temporary.join("linux-observation");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/linux_observation.c");
    let compiled = Command::new(env::var_os("CC").unwrap_or_else(|| "cc".into()))
        .args([
            "-std=c11",
            "-O2",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-pedantic",
        ])
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .output()
        .expect("native C compiler");
    assert!(
        compiled.status.success(),
        "C observation regression did not compile:\n{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let ran = Command::new(executable)
        .output()
        .expect("run C observation regression");
    assert!(
        ran.status.success(),
        "C observation regression failed:\n{}\n{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
}
