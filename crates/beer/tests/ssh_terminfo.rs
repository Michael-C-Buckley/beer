use std::process::Command;

#[test]
fn preserves_pty_options() {
  let status = Command::new("sh")
    .current_dir(env!("CARGO_MANIFEST_DIR"))
    .args(["shell/test-ssh-terminfo.sh", "shell/ssh-terminfo.sh"])
    .status()
    .expect("run OpenSSH terminfo regression");
  assert!(status.success(), "OpenSSH terminfo regression: {status}");
}
