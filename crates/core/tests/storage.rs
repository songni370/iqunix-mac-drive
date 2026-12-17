use iqunix_core::*;
use iqunix_device::*;
use std::{fs, path::Path, process::Command};
fn fixture() -> VIAController<SimulatedTransport> {
    VIAController::open(
        SimulatedTransport::new(8, 16, 4),
        VIADevice::new("MQ80", 0x320f, 0x5055, 1, "USB"),
        DeviceProfile::new(8, 16).with_lighting(LightingSpec::mq80()),
    )
    .unwrap()
}
#[test]
fn old_format_and_no_overwrite() {
    let b = snapshot(&mut fixture(), true).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("old.json");
    b.save(&f).unwrap();
    assert_eq!(Backup::load(&f).unwrap(), b);
    assert!(b.save(&f).is_err());
    let v = serde_json::to_value(b).unwrap();
    assert_eq!(v["device"]["vendorID"], 0x320f);
    assert!(v["lighting"]["effectSpeed"].is_number());
    assert!(v["macrosBase64"].is_string());
}
#[test]
fn invalid_or_unbacked_up_never_writes() {
    let mut c = fixture();
    let b = snapshot(&mut c, false).unwrap();
    let mut t = b.clone();
    let tmp = tempfile::NamedTempFile::new().unwrap();
    t.keymap.layers[0][48] = 41;
    assert!(apply(&mut c, &b, &t, tmp.path()).is_err());
    t.keymap.layers[0].pop();
    assert!(t.validate().is_err());
    assert!(!c
        .into_inner()
        .requests()
        .iter()
        .any(|r| matches!(r[0], 5 | 7 | 9 | 19)));
}
#[test]
fn stale_baseline_and_recovery() {
    let mut c = fixture();
    let b = snapshot(&mut c, false).unwrap();
    let mut t = b.clone();
    let tmp = tempfile::tempdir().unwrap();
    t.keymap.layers[0][48] = 41;
    let after = apply(&mut c, &b, &t, tmp.path()).unwrap();
    assert!(apply(&mut c, &b, &t, tmp.path()).is_err());
    let f = tmp
        .path()
        .read_dir()
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old = Backup::load(&f).unwrap();
    assert_eq!(old.keymap, b.keymap);
    apply(&mut c, &after, &old, tmp.path()).unwrap();
    assert_eq!(tmp.path().read_dir().unwrap().count(), 2);
    assert_eq!(snapshot(&mut c, false).unwrap().keymap, b.keymap);
}
#[test]
fn index_is_complete() {
    assert_eq!(index().len(), 1484);
}
#[test]
fn git_commit_is_local_without_device_or_push() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let env = [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("LC_ALL", "C"),
    ];
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .envs(env)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_iqunixctl"))
            .args(args)
            .env("HOME", &home)
            .envs(env)
            .current_dir(&home)
            .output()
            .unwrap()
    };
    let run = |args: &[&str]| {
        let output = cli(args);
        assert!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let origin = tmp.path().join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    let repo = tmp.path().join("repo");
    run(&["git-link", repo.to_str().unwrap(), "--auto-push"]);
    git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    fs::write(repo.join("unrelated.txt"), "unrelated").unwrap();
    fs::create_dir_all(repo.join("backups")).unwrap();
    fs::write(repo.join("backups/test.json"), "{}").unwrap();

    // `git-commit` needs no device, commits only the backups subdirectory, and
    // stays local even though auto-push is enabled.
    run(&["git-commit"]);
    assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    assert_eq!(
        git(&origin, &["rev-list", "--all", "--count"]).trim(),
        "0"
    );
    let tracked = git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tracked.contains("backups/test.json"));
    assert!(!tracked.contains("unrelated.txt"));
    run(&["git-commit"]);
    assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    assert!(!cli(&["git-commit", "extra"]).status.success());
}
