use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct CliEnv {
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

impl CliEnv {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_path_buf();
        Self { _tmp: tmp, home }
    }

    fn output(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_iqunixctl"))
            .args(args)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.home)
            .output()
            .unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(
            output.status.success(),
            "{args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn run_failure(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    fn git(&self, directory: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .current_dir(directory)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn repo(&self, name: &str) -> PathBuf {
        let path = self.home.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn config_path(&self) -> PathBuf {
        self.home
            .join("Library/Application Support/IQUNIX-DRIVE/git-backup.json")
    }
}

#[test]
fn isolated_git_workflow() {
    let env = CliEnv::new();
    let repo = env.home.join("repo");
    env.run(&["git-link", repo.to_str().unwrap()]);
    assert!(!env.home.join(".gitconfig").exists());
    fs::write(repo.join("unrelated.txt"), "unrelated").unwrap();
    fs::write(repo.join("backups/test.json"), "{}").unwrap();
    env.run(&["git-commit"]);
    let tracked = env.git(&repo, &["ls-tree", "-r", "--name-only", "HEAD"]);
    assert!(tracked.contains("backups/test.json"));
    assert!(!tracked.contains("unrelated.txt"));
    assert_eq!(env.git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    let status = env.run(&["git-status"]);
    assert!(status.contains("备份目录:"), "{status}");
    env.run(&["git-commit"]);
    assert_eq!(env.git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    env.run(&["git-unlink"]);
    assert!(repo.join("backups/test.json").exists());
    assert!(!env.config_path().exists());
    let failure = env.run_failure(&["git-status"]);
    assert!(failure.contains("git-link"), "{failure}");
}

#[test]
fn git_commit_is_local_only_and_ignores_auto_push() {
    let env = CliEnv::new();
    let origin = env.home.join("origin.git");
    fs::create_dir_all(&origin).unwrap();
    env.git(&origin, &["init", "--bare"]);
    let repo = env.home.join("repo-local-only");
    env.run(&["git-link", repo.to_str().unwrap(), "--auto-push"]);
    env.git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    fs::write(repo.join("backups/local.json"), "{}").unwrap();
    env.run(&["git-commit"]);
    assert_eq!(env.git(&repo, &["rev-list", "--count", "HEAD"]).trim(), "2");
    assert_eq!(
        env.git(&origin, &["rev-list", "--all", "--count"]).trim(),
        "0"
    );
    env.run(&["git-push"]);
    let branch = env.git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let branch = branch.trim();
    let bare_files = env.git(&origin, &["ls-tree", "-r", "--name-only", branch]);
    assert!(bare_files.contains("backups/local.json"));
}

#[test]
fn symlink_backups_and_symlink_targets_are_rejected() {
    let env = CliEnv::new();
    let outside = env.repo("outside");
    let repo = env.home.join("symlink-repo");
    fs::create_dir_all(&repo).unwrap();
    env.git(&repo, &["init"]);
    std::os::unix::fs::symlink(&outside, repo.join("backups")).unwrap();
    let failure = env.run_failure(&["git-link", repo.to_str().unwrap()]);
    assert!(failure.contains("符号链接"), "{failure}");
    assert!(!env.config_path().exists());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    let clone_target = env.home.join("clone-target");
    fs::create_dir_all(&clone_target).unwrap();
    let link_dest = env.home.join("clone-link");
    std::os::unix::fs::symlink(&clone_target, &link_dest).unwrap();
    let origin = env.home.join("origin-symlink.git");
    fs::create_dir_all(&origin).unwrap();
    env.git(&origin, &["init", "--bare"]);
    let failure = env.run_failure(&[
        "git-clone",
        origin.to_str().unwrap(),
        link_dest.to_str().unwrap(),
    ]);
    assert!(failure.contains("符号链接"), "{failure}");
    assert!(!env.config_path().exists());
    assert_eq!(fs::read_dir(&clone_target).unwrap().count(), 0);
}

#[test]
fn git_status_redacts_remote_credentials() {
    let env = CliEnv::new();
    let repo = env.home.join("credential-repo");
    env.run(&["git-link", repo.to_str().unwrap()]);
    env.git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://user:super,secret;'token)@example.invalid/repo.git",
        ],
    );
    let output = env.run(&["git-status"]);
    assert!(!output.contains("super"), "{output}");
    assert!(!output.contains("secret"), "{output}");
    assert!(!output.contains("token"), "{output}");
    assert!(!output.contains("user:"), "{output}");
    assert!(output.contains("***@example.invalid/repo.git"), "{output}");
}
