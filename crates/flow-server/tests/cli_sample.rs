use std::process::Command;

#[test]
fn historical_cli_prints_sample_summary() {
    let exe = env!("CARGO_BIN_EXE_flowline");
    let output = Command::new(exe)
        .args(["historical", "--symbol", "ES", "--sample"])
        .output()
        .expect("run flowline historical");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"symbol\": \"ESZ6\""));
    assert!(stdout.contains("\"poc\""));
    assert!(stdout.contains("\"sweeps\""));
    assert!(stdout.contains("\"sweep_absorptions\""));
    assert!(stdout.contains("\"gex_levels\""));
}
