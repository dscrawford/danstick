//! `forget` deletes saved profiles only when it was clearly asked to.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn saved_profile(root: &Path) -> PathBuf {
    let devices = root.join("data/danstick/devices");
    std::fs::create_dir_all(&devices).expect("devices dir");
    let path = devices.join("045e_0b13_Xbox_Wireless_Controller.json");
    std::fs::write(&path, r#"{"signature": "045e:0b13", "mappings": {}}"#).expect("profile");
    path
}

fn forget(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_danstick-rs"))
        .arg("forget")
        .args(args)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .stdin(Stdio::null())
        .output()
        .expect("run danstick forget")
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("danstick-forget-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    root
}

#[test]
fn help_prints_usage_and_deletes_nothing() {
    let root = scratch("help");
    let profile = saved_profile(&root);
    let out = forget(&root, &["--all", "--help"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("usage: danstick forget"));
    assert!(profile.exists(), "--help deleted a profile");
}

#[test]
fn an_unknown_flag_fails_and_deletes_nothing() {
    let root = scratch("unknown");
    let profile = saved_profile(&root);
    let out = forget(&root, &["--all", "--pad"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("usage: danstick forget"));
    assert!(profile.exists(), "an unknown flag deleted a profile");
}

#[test]
fn with_no_terminal_to_ask_on_it_needs_yes() {
    let root = scratch("no-tty");
    let profile = saved_profile(&root);
    let out = forget(&root, &["--all"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--yes"));
    assert!(profile.exists(), "forget deleted without asking");
}

#[test]
fn yes_forgets() {
    let root = scratch("yes");
    let profile = saved_profile(&root);
    let out = forget(&root, &["--all", "--yes"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!profile.exists());
}
