//! The fast tier's stress check: the budgeted sweep, run by the binary this build made.

use std::path::Path;
use std::process::Command;

#[test]
fn the_budgeted_sweep_stays_inside_its_budgets() {
    let budgets = Path::new(env!("CARGO_MANIFEST_DIR")).join("budgets.json");
    let jsonl = Path::new(env!("CARGO_TARGET_TMPDIR")).join("stress.jsonl");
    let _ = std::fs::remove_file(&jsonl);
    let run = Command::new(env!("CARGO_BIN_EXE_danstick-bench"))
        .arg("--check")
        .arg(&budgets)
        .arg("--jsonl")
        .arg(&jsonl)
        .output()
        .expect("danstick-bench runs");
    let said = String::from_utf8_lossy(&run.stderr);
    eprintln!("{said}");
    assert!(
        run.status.success(),
        "outside its budgets; every record is in {}",
        jsonl.display()
    );
    let records = std::fs::read_to_string(&jsonl).expect("the sweep's records");
    assert_eq!(records.lines().count(), 30, "points swept");
}
