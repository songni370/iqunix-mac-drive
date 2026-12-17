use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DEFAULT_BACKUPS_SUBDIRECTORY: &str = "backups";
const DEFAULT_IDENTITY_NAME: &str = "IQUNIX-DRIVE";
const DEFAULT_IDENTITY_EMAIL: &str = "iqunix-drive@localhost";
const BACKUP_COMMIT_MESSAGE: &str = "IQUNIX-DRIVE: update backups";
const INIT_COMMIT_MESSAGE: &str = "IQUNIX-DRIVE: initialize backup repository";

fn default_backups_subdirectory() -> String {
    DEFAULT_BACKUPS_SUBDIRECTORY.into()
}

fn default_auto_commit() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitBackupConfig {
    pub repo_path: String,
    #[serde(default = "default_backups_subdirectory")]
    pub backups_subdirectory: String,
    #[serde(default = "default_auto_commit")]
    pub auto_commit: bool,
    #[serde(default)]
    pub auto_push: bool,
}

impl Default for GitBackupConfig {
    fn default() -> Self {
        Self {
            repo_path: String::new(),
            backups_subdirectory: default_backups_subdirectory(),
            auto_commit: default_auto_commit(),
            auto_push: false,
        }
    }
}

impl GitBackupConfig {
    fn repo_dir(&self) -> Result<PathBuf> {
        ensure!(
            !self.repo_path.trim().is_empty(),
            "Git 备份配置缺少仓库路径"
        );
        absolutize(Path::new(&self.repo_path))
    }

    fn backups_directory(&self) -> Result<PathBuf> {
        validate_backups_subdirectory(&self.backups_subdirectory)?;
        let mut dir = self.repo_dir()?;
        ensure!(
            !dir.is_symlink(),
            "仓库路径不能是符号链接：{}",
            dir.display()
        );
        for part in Path::new(&self.backups_subdirectory).components() {
            dir.push(part);
            ensure!(
                !dir.is_symlink(),
                "备份路径不能经过符号链接：{}",
                dir.display()
            );
        }
        Ok(dir)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.repo_path.trim().is_empty(),
            "Git 备份配置缺少仓库路径"
        );
        validate_backups_subdirectory(&self.backups_subdirectory)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitRepoStatus {
    pub path: String,
    pub branch: String,
    pub remote_url: Option<String>,
    pub last_commit_short: Option<String>,
    pub last_commit_subject: Option<String>,
    pub last_commit_date: Option<String>,
    pub dirty_file_count: usize,
    pub backup_dirty_file_count: usize,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
}

impl GitRepoStatus {
    pub fn has_remote(&self) -> bool {
        self.remote_url.as_deref().is_some_and(|v| !v.is_empty())
    }

    pub fn is_clean(&self) -> bool {
        self.dirty_file_count == 0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitCommitResult {
    pub committed: bool,
    pub short_hash: Option<String>,
    pub pushed: bool,
    pub push_summary: Option<String>,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitOutput {
    pub arguments: Vec<String>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub timed_out: bool,
}

impl GitOutput {
    pub fn succeeded(&self) -> bool {
        self.exit_code == 0 && !self.timed_out
    }

    pub fn trimmed_stdout(&self) -> String {
        self.stdout.trim().to_string()
    }

    pub fn trimmed_stderr(&self) -> String {
        self.stderr.trim().to_string()
    }
}

struct RawOutput {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

impl RawOutput {
    fn to_public(&self, arguments: &[&str]) -> GitOutput {
        GitOutput {
            arguments: arguments.iter().map(|a| sanitize_credentials(a)).collect(),
            stdout: sanitize_credentials(&self.stdout),
            stderr: sanitize_credentials(&self.stderr),
            exit_code: self.exit_code,
            timed_out: false,
        }
    }
}

fn config_path() -> PathBuf {
    crate::root().join("git-backup.json")
}

fn validate_backups_subdirectory(subdirectory: &str) -> Result<()> {
    ensure!(!subdirectory.trim().is_empty(), "备份子目录不能为空");
    let path = Path::new(subdirectory);
    ensure!(!path.is_absolute(), "备份子目录必须是仓库内的相对路径");
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                ensure!(
                    !part.to_string_lossy().eq_ignore_ascii_case(".git"),
                    "备份子目录不能指向 Git 元数据目录"
                );
                has_normal = true;
            }
            _ => bail!("备份子目录必须是仓库内的相对路径"),
        }
    }
    ensure!(has_normal, "备份子目录不能为空");
    Ok(())
}

fn expand_tilde_path(path: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    path.to_path_buf()
}

fn absolutize(path: &Path) -> Result<PathBuf> {
    let expanded = expand_tilde_path(path);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .context("无法读取当前目录")?
            .join(expanded)
    };
    let mut cleaned = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => cleaned.push(prefix.as_os_str()),
            Component::RootDir => cleaned.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                cleaned.pop();
            }
            Component::Normal(part) => cleaned.push(part),
        }
    }
    Ok(cleaned)
}

fn is_url_host_char(ch: char) -> bool {
    !ch.is_ascii()
        || ch.is_ascii_alphanumeric()
        || matches!(ch, '.' | '-' | '_' | ':' | '[' | ']' | '%' | '~')
}

/// Remove credentials embedded in URL user-info (for example
/// `https://user:token@host/repo.git`) before any text is logged or shown.
fn sanitize_credentials(input: &str) -> String {
    // Legal userinfo characters include sub-delims such as `,`, `;`, `'` and
    // `)`. Only stop scanning the authority on characters that cannot appear
    // in a raw URL authority or that clearly wrap it in surrounding text.
    const AUTHORITY_TERMINATORS: &[char] = &['/', '?', '#', '"', '`', '<', '>', '\\'];
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        let Some(relative) = input[cursor..].find("://") else {
            output.push_str(&input[cursor..]);
            break;
        };
        let scheme_end = cursor + relative;
        let authority_start = scheme_end + 3;
        output.push_str(&input[cursor..authority_start]);

        let tail = &input[authority_start..];
        let candidate_len = tail
            .char_indices()
            .find(|(_, ch)| ch.is_whitespace() || AUTHORITY_TERMINATORS.contains(ch))
            .map_or(tail.len(), |(offset, _)| offset);
        let candidate = &tail[..candidate_len];

        if let Some(at) = candidate.rfind('@') {
            output.push_str("***@");
            let host_tail = &candidate[at + 1..];
            let host_len = host_tail
                .char_indices()
                .find(|(_, ch)| !is_url_host_char(*ch))
                .map_or(host_tail.len(), |(offset, _)| offset);
            output.push_str(&host_tail[..host_len]);
            cursor = authority_start + at + 1 + host_len;
        } else {
            let host_len = candidate
                .char_indices()
                .find(|(_, ch)| !is_url_host_char(*ch))
                .map_or(candidate.len(), |(offset, _)| offset);
            output.push_str(&candidate[..host_len]);
            cursor = authority_start + host_len;
        }
    }
    output
}

fn git_program() -> PathBuf {
    let mac_git = Path::new("/usr/bin/git");
    if mac_git.is_file() {
        mac_git.to_path_buf()
    } else {
        PathBuf::from("git")
    }
}

fn sanitized_command(arguments: &[&str]) -> String {
    sanitize_credentials(&format!("git {}", arguments.join(" ")))
}

fn run_git(
    arguments: &[&str],
    directory: &Path,
    timeout: Duration,
    env: &[(String, String)],
) -> Result<RawOutput> {
    let mut command = Command::new(git_program());
    command
        .args(arguments)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("LC_ALL", "C")
        .env("GIT_PAGER", "cat")
        .env("GIT_ASKPASS", "/usr/bin/false");
    for (key, value) in env {
        command.env(key, value);
    }

    let mut child = command.spawn().with_context(|| {
        format!(
            "无法执行 git，请安装 Xcode Command Line Tools：xcode-select --install（命令：{}）",
            sanitized_command(arguments)
        )
    })?;
    let mut stdout_pipe = child.stdout.take().context("无法读取 git 输出")?;
    let mut stderr_pipe = child.stderr.take().context("无法读取 git 错误输出")?;
    let stdout_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buffer);
        buffer
    });
    let stderr_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buffer);
        buffer
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().context("无法等待 git 进程")? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                bail!("git 命令超时：{}", sanitized_command(arguments));
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(RawOutput {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code: status.code().unwrap_or(-1),
    })
}

fn command_failed(arguments: &[&str], output: &RawOutput) -> anyhow::Error {
    let detail = output.stderr.trim();
    let detail = if detail.is_empty() {
        "（无错误输出）"
    } else {
        detail
    };
    anyhow::anyhow!(
        "git 命令失败（exit {}）：{}\n{}",
        output.exit_code,
        sanitized_command(arguments),
        sanitize_credentials(detail)
    )
}

fn ensure_success(arguments: &[&str], output: RawOutput) -> Result<RawOutput> {
    if output.exit_code == 0 {
        Ok(output)
    } else {
        Err(command_failed(arguments, &output))
    }
}

fn load_config_at(path: &Path) -> Result<Option<GitBackupConfig>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("无法读取 Git 备份配置：{}", path.display()))
        }
    };
    let config: GitBackupConfig = serde_json::from_slice(&bytes).context("Git 备份配置格式无效")?;
    config.validate()?;
    Ok(Some(config))
}

fn save_config_at(path: &Path, config: Option<&GitBackupConfig>) -> Result<()> {
    match config {
        Some(config) => {
            config.validate()?;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            fs::create_dir_all(parent).context("无法创建配置目录")?;
            let mut temp =
                tempfile::NamedTempFile::new_in(parent).context("无法创建临时配置文件")?;
            let mut bytes = serde_json::to_vec_pretty(config)?;
            bytes.push(b'\n');
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist(path)
                .map_err(|error| error.error)
                .context("无法保存 Git 备份配置")?;
        }
        None => match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("无法解除 Git 备份链接：{}", path.display()))
            }
        },
    }
    Ok(())
}

fn load_config_or_throw_at(path: &Path) -> Result<GitBackupConfig> {
    load_config_at(path)?.context(
        "尚未链接 Git 备份仓库，请先运行 iqunixctl git-link <路径> 或 git-clone <remote> <路径>",
    )
}

fn linked_backups_at(config_path: &Path) -> Result<Option<PathBuf>> {
    match load_config_at(config_path)? {
        Some(config) => Ok(Some(config.backups_directory()?)),
        None => Ok(None),
    }
}

/// Return the backups directory inside the linked Git repository, or `None`
/// when no repository is linked.
pub fn linked_backups() -> Result<Option<PathBuf>> {
    linked_backups_at(&config_path())
}

fn is_repository(path: &Path, env: &[(String, String)]) -> bool {
    if !path.is_dir() {
        return false;
    }
    match run_git(
        &["rev-parse", "--is-inside-work-tree"],
        path,
        Duration::from_secs(10),
        env,
    ) {
        Ok(output) => output.exit_code == 0 && output.stdout.trim() == "true",
        Err(_) => false,
    }
}

fn current_branch(repo: &Path, env: &[(String, String)]) -> String {
    let arguments = ["symbolic-ref", "--short", "-q", "HEAD"];
    if let Ok(output) = run_git(&arguments, repo, Duration::from_secs(10), env) {
        if output.exit_code == 0 {
            let branch = output.stdout.trim();
            if !branch.is_empty() {
                return branch.to_string();
            }
        }
    }
    let arguments = ["rev-parse", "--abbrev-ref", "HEAD"];
    if let Ok(output) = run_git(&arguments, repo, Duration::from_secs(10), env) {
        if output.exit_code == 0 {
            let branch = output.stdout.trim();
            if !branch.is_empty() && branch != "HEAD" {
                return branch.to_string();
            }
        }
    }
    "main".into()
}

fn has_origin_remote(repo: &Path, env: &[(String, String)]) -> bool {
    match run_git(
        &["config", "--get", "remote.origin.url"],
        repo,
        Duration::from_secs(10),
        env,
    ) {
        Ok(output) => output.exit_code == 0 && !output.stdout.trim().is_empty(),
        Err(_) => false,
    }
}

fn remote_url(repo: &Path, env: &[(String, String)]) -> Option<String> {
    let output = run_git(
        &["config", "--get", "remote.origin.url"],
        repo,
        Duration::from_secs(10),
        env,
    )
    .ok()?;
    if output.exit_code != 0 {
        return None;
    }
    let url = output.stdout.trim();
    if url.is_empty() {
        None
    } else {
        Some(sanitize_credentials(url))
    }
}

fn ensure_identity(repo: &Path, env: &[(String, String)]) -> Result<()> {
    for (key, fallback) in [
        ("user.name", DEFAULT_IDENTITY_NAME),
        ("user.email", DEFAULT_IDENTITY_EMAIL),
    ] {
        let get_args = ["config", "--get", key];
        let existing = run_git(&get_args, repo, Duration::from_secs(10), env)?;
        let has_value = existing.exit_code == 0 && !existing.stdout.trim().is_empty();
        if !has_value {
            let set_args = ["config", "--local", key, fallback];
            let output = run_git(&set_args, repo, Duration::from_secs(10), env)?;
            ensure_success(&set_args, output)?;
        }
    }
    Ok(())
}

fn status_for(config: &GitBackupConfig, env: &[(String, String)]) -> Result<GitRepoStatus> {
    config.validate()?;
    let _ = config.backups_directory()?;
    let repo = config.repo_dir()?;
    ensure!(
        is_repository(&repo, env),
        "该目录不是 Git 仓库：{}",
        repo.display()
    );
    let branch = current_branch(&repo, env);
    let remote = remote_url(&repo, env);

    let mut last_short = None;
    let mut last_subject = None;
    let mut last_date = None;
    let log_args = ["log", "-1", "--pretty=%h%x1f%s%x1f%cI"];
    if let Ok(log) = run_git(&log_args, &repo, Duration::from_secs(10), env) {
        if log.exit_code == 0 {
            let line = log.stdout.trim();
            if !line.is_empty() {
                let mut parts = line.split('\u{1f}');
                last_short = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
                last_subject = parts
                    .next()
                    .map(sanitize_credentials)
                    .filter(|s| !s.is_empty());
                last_date = parts.next().filter(|s| !s.is_empty()).map(str::to_string);
            }
        }
    }

    let dirty_args = ["status", "--porcelain"];
    let dirty = ensure_success(
        &dirty_args,
        run_git(&dirty_args, &repo, Duration::from_secs(20), env)?,
    )?;
    let backup_dirty_args = ["status", "--porcelain", "--", &config.backups_subdirectory];
    let backup_dirty = ensure_success(
        &backup_dirty_args,
        run_git(&backup_dirty_args, &repo, Duration::from_secs(20), env)?,
    )?;
    let dirty_count = dirty
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    let backup_dirty_count = backup_dirty
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();

    let mut ahead = None;
    let mut behind = None;
    if remote.is_some() {
        let count_args = ["rev-list", "--left-right", "--count", "@{u}...HEAD"];
        if let Ok(count) = run_git(&count_args, &repo, Duration::from_secs(20), env) {
            if count.exit_code == 0 {
                let values: Vec<_> = count
                    .stdout
                    .split_whitespace()
                    .filter_map(|part| part.parse::<u32>().ok())
                    .collect();
                if values.len() == 2 {
                    behind = Some(values[0]);
                    ahead = Some(values[1]);
                }
            }
        }
    }

    Ok(GitRepoStatus {
        path: repo.to_string_lossy().into_owned(),
        branch,
        remote_url: remote,
        last_commit_short: last_short,
        last_commit_subject: last_subject,
        last_commit_date: last_date,
        dirty_file_count: dirty_count,
        backup_dirty_file_count: backup_dirty_count,
        ahead,
        behind,
    })
}

fn init_repository_at(directory: &Path, env: &[(String, String)]) -> Result<GitBackupConfig> {
    ensure!(
        !directory.is_symlink(),
        "仓库路径不能是符号链接：{}",
        directory.display()
    );
    if directory.exists() {
        ensure!(
            directory.is_dir(),
            "该路径不是目录，无法初始化 Git 仓库：{}",
            directory.display()
        );
    }
    fs::create_dir_all(directory).context("无法创建仓库目录")?;
    let init_args = ["init"];
    let output = run_git(&init_args, directory, Duration::from_secs(30), env)?;
    ensure_success(&init_args, output)?;

    let mut config = GitBackupConfig {
        repo_path: directory.to_string_lossy().into_owned(),
        ..GitBackupConfig::default()
    };
    config.validate()?;
    let backups = config.backups_directory()?;
    fs::create_dir_all(&backups).context("无法创建备份目录")?;
    let keep = backups.join(".gitkeep");
    if !keep.exists() {
        fs::write(&keep, b"").context("无法创建备份目录占位文件")?;
    }
    ensure_identity(directory, env)?;
    let add_args = ["add", "--", &config.backups_subdirectory];
    let output = run_git(&add_args, directory, Duration::from_secs(30), env)?;
    ensure_success(&add_args, output)?;
    let commit_args = [
        "commit",
        "-m",
        INIT_COMMIT_MESSAGE,
        "--",
        &config.backups_subdirectory,
    ];
    let output = run_git(&commit_args, directory, Duration::from_secs(30), env)?;
    ensure_success(&commit_args, output)?;
    config.auto_commit = true;
    config.auto_push = false;
    Ok(config)
}

fn link_repository_at(
    raw_path: &str,
    auto_push: bool,
    env: &[(String, String)],
) -> Result<(GitBackupConfig, bool)> {
    let directory = absolutize(Path::new(raw_path))?;
    ensure!(
        !directory.is_symlink(),
        "仓库路径不能是符号链接：{}",
        directory.display()
    );
    let (mut config, initialized) = if is_repository(&directory, env) {
        (
            GitBackupConfig {
                repo_path: directory.to_string_lossy().into_owned(),
                ..GitBackupConfig::default()
            },
            false,
        )
    } else {
        (init_repository_at(&directory, env)?, true)
    };
    config.validate()?;
    fs::create_dir_all(config.backups_directory()?).context("无法创建备份目录")?;
    config.auto_commit = true;
    config.auto_push = auto_push;
    Ok((config, initialized))
}

fn resolve_clone_remote(remote: &str) -> Result<String> {
    let looks_like_url =
        remote.contains("://") || remote.starts_with("git@") || remote.starts_with("ssh");
    if looks_like_url {
        Ok(remote.to_string())
    } else {
        let path = absolutize(Path::new(remote))?;
        Ok(path.to_string_lossy().into_owned())
    }
}

fn clone_repository_at(
    remote: &str,
    raw_destination: &str,
    auto_push: bool,
    env: &[(String, String)],
) -> Result<GitBackupConfig> {
    ensure!(!remote.trim().is_empty(), "缺少远程仓库地址");
    let destination = absolutize(Path::new(raw_destination))?;
    ensure!(
        !destination.is_symlink(),
        "目标路径不能是符号链接：{}",
        destination.display()
    );
    if destination.exists() {
        ensure!(
            destination.is_dir(),
            "目标目录不是空目录，无法克隆：{}",
            destination.display()
        );
        let mut entries = fs::read_dir(&destination).context("无法读取目标目录")?;
        ensure!(
            entries.next().is_none(),
            "目标目录不是空目录，无法克隆：{}",
            destination.display()
        );
    }
    let parent = destination
        .parent()
        .context("无效的克隆目标路径")?
        .to_path_buf();
    fs::create_dir_all(&parent).context("无法创建目标目录的父目录")?;
    let remote_spec = resolve_clone_remote(remote)?;
    let destination_string = destination.to_string_lossy().into_owned();
    let clone_args = ["clone", remote_spec.as_str(), destination_string.as_str()];
    let output = run_git(&clone_args, &parent, Duration::from_secs(180), env)?;
    ensure_success(&clone_args, output)?;
    let config = GitBackupConfig {
        repo_path: destination_string,
        backups_subdirectory: default_backups_subdirectory(),
        auto_commit: true,
        auto_push,
    };
    config.validate()?;
    fs::create_dir_all(config.backups_directory()?).context("无法创建备份目录")?;
    Ok(config)
}

fn commit_backups(
    config: &GitBackupConfig,
    message: &str,
    push_if_configured: Option<bool>,
    env: &[(String, String)],
) -> Result<GitCommitResult> {
    config.validate()?;
    let repo = config.repo_dir()?;
    ensure!(
        is_repository(&repo, env),
        "该目录不是 Git 仓库：{}",
        repo.display()
    );
    let backups = config.backups_directory()?;
    fs::create_dir_all(&backups).context("无法创建备份目录")?;

    let pending_args = ["status", "--porcelain", "--", &config.backups_subdirectory];
    let pending = ensure_success(
        &pending_args,
        run_git(&pending_args, &repo, Duration::from_secs(20), env)?,
    )?;
    if pending.stdout.trim().is_empty() {
        return Ok(GitCommitResult {
            committed: false,
            short_hash: None,
            pushed: false,
            push_summary: None,
            summary: "没有新的备份文件需要提交".into(),
        });
    }

    ensure_identity(&repo, env)?;
    let add_args = ["add", "--", &config.backups_subdirectory];
    ensure_success(
        &add_args,
        run_git(&add_args, &repo, Duration::from_secs(30), env)?,
    )?;
    let commit_args = ["commit", "-m", message, "--", &config.backups_subdirectory];
    ensure_success(
        &commit_args,
        run_git(&commit_args, &repo, Duration::from_secs(30), env)?,
    )?;
    let hash_args = ["rev-parse", "--short", "HEAD"];
    let hash = run_git(&hash_args, &repo, Duration::from_secs(10), env)?
        .stdout
        .trim()
        .to_string();
    let short_hash = (!hash.is_empty()).then_some(hash);

    let should_push = push_if_configured.unwrap_or(config.auto_push);
    let mut pushed = false;
    let mut push_summary = None;
    if should_push {
        match push_repository(config, env) {
            Ok(output) if output.succeeded() => {
                pushed = true;
                let detail = output.trimmed_stderr();
                push_summary = Some(if detail.is_empty() {
                    "推送成功".into()
                } else {
                    detail
                });
            }
            Ok(output) => {
                let detail = output.trimmed_stderr();
                let detail = if detail.is_empty() {
                    output.trimmed_stdout()
                } else {
                    detail
                };
                push_summary = Some(if detail.is_empty() {
                    "推送失败".into()
                } else {
                    detail
                });
            }
            Err(error) => {
                push_summary = Some(sanitize_credentials(&format!("{error:#}")));
            }
        }
    }

    let summary = match &short_hash {
        Some(hash) => format!("已提交 {hash}"),
        None => "已提交".into(),
    };
    Ok(GitCommitResult {
        committed: true,
        short_hash,
        pushed,
        push_summary,
        summary,
    })
}

fn push_repository(config: &GitBackupConfig, env: &[(String, String)]) -> Result<GitOutput> {
    config.validate()?;
    let repo = config.repo_dir()?;
    ensure!(
        is_repository(&repo, env),
        "该目录不是 Git 仓库：{}",
        repo.display()
    );
    ensure!(
        has_origin_remote(&repo, env),
        "这个 Git 仓库没有 remote（origin），无法推送/拉取。请先添加远程仓库：git remote add origin <url>"
    );
    let branch = current_branch(&repo, env);
    let first_args = ["push"];
    let mut output = run_git(&first_args, &repo, Duration::from_secs(120), env)?;
    if output.exit_code != 0 {
        let message = output.stderr.to_lowercase();
        let missing_upstream = message.contains("no upstream")
            || message.contains("set-upstream")
            || message.contains("has no upstream branch");
        if missing_upstream {
            let fallback_args = ["push", "-u", "origin", branch.as_str()];
            output = run_git(&fallback_args, &repo, Duration::from_secs(120), env)?;
            return Ok(output.to_public(&fallback_args));
        }
    }
    Ok(output.to_public(&first_args))
}

fn pull_repository(config: &GitBackupConfig, env: &[(String, String)]) -> Result<GitOutput> {
    config.validate()?;
    let repo = config.repo_dir()?;
    ensure!(
        is_repository(&repo, env),
        "该目录不是 Git 仓库：{}",
        repo.display()
    );
    ensure!(
        has_origin_remote(&repo, env),
        "这个 Git 仓库没有 remote（origin），无法推送/拉取。请先添加远程仓库：git remote add origin <url>"
    );
    let arguments = ["pull", "--ff-only"];
    let output = run_git(&arguments, &repo, Duration::from_secs(120), env)?;
    Ok(output.to_public(&arguments))
}

fn print_git_status(config: &GitBackupConfig, status: &GitRepoStatus) {
    println!("Git 备份仓库: {}", status.path);
    println!(
        "分支: {}   远程: {}",
        status.branch,
        status.remote_url.as_deref().unwrap_or("（无）")
    );
    if let Some(short) = &status.last_commit_short {
        println!(
            "最近提交: {} {}",
            short,
            status.last_commit_subject.as_deref().unwrap_or("")
        );
    } else {
        println!("最近提交: （还没有提交）");
    }
    let mut line = if status.is_clean() {
        "工作区: 干净".to_string()
    } else {
        format!("工作区: {} 个未提交文件", status.dirty_file_count)
    };
    if status.backup_dirty_file_count > 0 {
        line.push_str(&format!(
            "（其中备份目录 {} 个）",
            status.backup_dirty_file_count
        ));
    }
    if let (Some(ahead), Some(behind)) = (status.ahead, status.behind) {
        line.push_str(&format!("  领先 {ahead} / 落后 {behind}"));
    }
    println!("{line}");
    if let Ok(directory) = config.backups_directory() {
        println!("备份目录: {}", directory.display());
    }
}

fn cmd_git_link(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    let mut path: Option<&str> = None;
    let mut auto_push = false;
    for arg in args {
        match *arg {
            "--auto-push" => auto_push = true,
            value if value.starts_with("--") => bail!("未知选项：{value}"),
            value if path.is_none() => path = Some(value),
            _ => bail!("用法: iqunixctl git-link <仓库路径> [--auto-push]"),
        }
    }
    let path = path.context("用法: iqunixctl git-link <仓库路径> [--auto-push]")?;
    let (config, initialized) = link_repository_at(path, auto_push, env)?;
    save_config_at(config_path, Some(&config))?;
    if initialized {
        println!("已初始化新的 Git 仓库: {}", config.repo_path);
    } else {
        println!("链接已有 Git 仓库: {}", config.repo_path);
    }
    let status = status_for(&config, env)?;
    print_git_status(&config, &status);
    Ok(())
}

fn cmd_git_clone(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    let mut positional: Vec<&str> = Vec::new();
    let mut auto_push = false;
    for arg in args {
        match *arg {
            "--auto-push" => auto_push = true,
            value if value.starts_with("--") => bail!("未知选项：{value}"),
            value => positional.push(value),
        }
    }
    ensure!(
        positional.len() == 2,
        "用法: iqunixctl git-clone <remote> <目标路径> [--auto-push]"
    );
    let config = clone_repository_at(positional[0], positional[1], auto_push, env)?;
    save_config_at(config_path, Some(&config))?;
    println!("已克隆并链接: {}", config.repo_path);
    let status = status_for(&config, env)?;
    print_git_status(&config, &status);
    Ok(())
}

fn cmd_git_status(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    ensure!(args.is_empty(), "用法: iqunixctl git-status");
    let config = load_config_or_throw_at(config_path)?;
    let status = status_for(&config, env)?;
    print_git_status(&config, &status);
    Ok(())
}

fn cmd_git_backup(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    let mut push = false;
    let mut local_only = false;
    for arg in args {
        match *arg {
            "--push" => push = true,
            "--local-only" => local_only = true,
            value => {
                bail!("未知参数：{value}（用法: iqunixctl git-backup [--push] [--local-only]）")
            }
        }
    }
    ensure!(!(push && local_only), "--push 与 --local-only 不能同时使用");
    let config = load_config_or_throw_at(config_path)?;
    let push_override = if local_only {
        Some(false)
    } else if push {
        Some(true)
    } else {
        None
    };
    let result = commit_backups(&config, BACKUP_COMMIT_MESSAGE, push_override, env)?;
    println!("{}", result.summary);
    if let Some(summary) = &result.push_summary {
        if !summary.is_empty() {
            println!(
                "推送: {} {}",
                if result.pushed { "成功" } else { "失败" },
                summary
            );
        }
    }
    ensure!(
        result.push_summary.is_none() || result.pushed,
        "本地提交已保留，推送失败"
    );
    let status = status_for(&config, env)?;
    print_git_status(&config, &status);
    Ok(())
}

fn cmd_git_push(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    ensure!(args.is_empty(), "用法: iqunixctl git-push");
    let config = load_config_or_throw_at(config_path)?;
    let output = push_repository(&config, env)?;
    if !output.succeeded() {
        let detail = output.trimmed_stderr();
        let detail = if detail.is_empty() {
            output.trimmed_stdout()
        } else {
            detail
        };
        bail!(
            "{}",
            if detail.is_empty() {
                "推送失败".into()
            } else {
                detail
            }
        );
    }
    println!("推送成功。");
    Ok(())
}

fn cmd_git_pull(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    ensure!(args.is_empty(), "用法: iqunixctl git-pull");
    let config = load_config_or_throw_at(config_path)?;
    let output = pull_repository(&config, env)?;
    if !output.succeeded() {
        let detail = output.trimmed_stderr();
        let detail = if detail.is_empty() {
            output.trimmed_stdout()
        } else {
            detail
        };
        bail!(
            "{}",
            if detail.is_empty() {
                "拉取失败".into()
            } else {
                detail
            }
        );
    }
    println!("拉取成功。");
    let status = status_for(&config, env)?;
    print_git_status(&config, &status);
    Ok(())
}

fn cmd_git_unlink(args: &[&str], config_path: &Path) -> Result<()> {
    ensure!(args.is_empty(), "用法: iqunixctl git-unlink");
    save_config_at(config_path, None)?;
    println!("已解除 Git 备份仓库链接（本地文件不会被删除）。");
    Ok(())
}

fn dispatch(args: &[&str], config_path: &Path, env: &[(String, String)]) -> Result<()> {
    let subcommand = args.first().copied().context("缺少 Git 子命令")?;
    let rest = &args[1..];
    match subcommand {
        "git-link" => cmd_git_link(rest, config_path, env),
        "git-clone" => cmd_git_clone(rest, config_path, env),
        "git-status" => cmd_git_status(rest, config_path, env),
        "git-backup" => cmd_git_backup(rest, config_path, env),
        "git-push" => cmd_git_push(rest, config_path, env),
        "git-pull" => cmd_git_pull(rest, config_path, env),
        "git-unlink" => cmd_git_unlink(rest, config_path),
        other => bail!("未知 Git 子命令：{other}"),
    }
}

/// Entry point for the `git-*` CLI subcommands. `args[0]` is the subcommand
/// (`git-link`, `git-clone`, `git-status`, `git-backup`, `git-push`,
/// `git-pull`, or `git-unlink`).
pub fn cli(args: &[&str]) -> Result<()> {
    dispatch(args, &config_path(), &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestEnv {
        _temp: tempfile::TempDir,
        root: PathBuf,
        config_path: PathBuf,
        env: Vec<(String, String)>,
    }

    impl TestEnv {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().to_path_buf();
            let home = root.join("home");
            fs::create_dir_all(&home).unwrap();
            let config_path = root.join("app-support").join("git-backup.json");
            let env = vec![
                ("HOME".into(), home.to_string_lossy().into_owned()),
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_SYSTEM".into(), "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ];
            Self {
                _temp: temp,
                root,
                config_path,
                env,
            }
        }

        fn run(&self, args: &[&str]) -> Result<()> {
            dispatch(args, &self.config_path, &self.env)
        }

        fn git(&self, directory: &Path, args: &[&str]) -> String {
            let mut command = Command::new(git_program());
            command
                .args(args)
                .current_dir(directory)
                .stdin(Stdio::null())
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("LC_ALL", "C");
            for (key, value) in &self.env {
                command.env(key, value);
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        fn git_allow_failure(&self, directory: &Path, args: &[&str]) -> std::process::Output {
            let mut command = Command::new(git_program());
            command
                .args(args)
                .current_dir(directory)
                .stdin(Stdio::null())
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("LC_ALL", "C");
            for (key, value) in &self.env {
                command.env(key, value);
            }
            command.output().unwrap()
        }

        fn config(&self) -> Option<GitBackupConfig> {
            load_config_at(&self.config_path).unwrap()
        }

        fn status(&self) -> GitRepoStatus {
            let config = self.config().unwrap();
            status_for(&config, &self.env).unwrap()
        }

        fn repo(&self, name: &str) -> PathBuf {
            let path = self.root.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    fn path_str(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn link_and_backup_only_commit_backups() {
        let test = TestEnv::new();
        let repo = test.repo("my-repo");
        fs::write(repo.join("notes.txt"), "keep me\n").unwrap();
        fs::write(repo.join(".hidden"), "dot\n").unwrap();

        test.run(&["git-link", &path_str(&repo)]).unwrap();
        let config = test.config().unwrap();
        assert_eq!(config.repo_path, path_str(&repo));
        assert_eq!(config.backups_subdirectory, "backups");
        assert!(config.auto_commit);
        assert!(!config.auto_push);
        assert!(repo.join("backups/.gitkeep").is_file());
        assert_eq!(
            linked_backups_at(&test.config_path).unwrap(),
            Some(repo.join("backups"))
        );
        assert!(!test.root.join("home/.gitconfig").exists());
        assert_eq!(
            test.git(&repo, &["config", "--local", "user.name"]).trim(),
            DEFAULT_IDENTITY_NAME
        );

        let initial_files = test.git(&repo, &["show", "--name-only", "--pretty=format:", "HEAD"]);
        let initial_files: Vec<_> = initial_files
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(initial_files, vec!["backups/.gitkeep"]);
        let initial_status = test.git(&repo, &["status", "--porcelain"]);
        assert!(initial_status.contains("?? notes.txt"));
        assert!(initial_status.contains("?? .hidden"));

        fs::write(repo.join("backups/one.json"), "{\"one\":true}\n").unwrap();
        fs::write(repo.join("unrelated.txt"), "do not commit\n").unwrap();
        test.git(&repo, &["add", "--", "unrelated.txt"]);
        test.run(&["git-backup"]).unwrap();

        let last_files = test.git(&repo, &["show", "--name-only", "--pretty=format:", "HEAD"]);
        let last_files: Vec<_> = last_files
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(last_files, vec!["backups/one.json"]);
        assert!(!test
            .git_allow_failure(&repo, &["cat-file", "-e", "HEAD:unrelated.txt"])
            .status
            .success());
        let porcelain = test.git(&repo, &["status", "--porcelain"]);
        assert!(porcelain.contains("A  unrelated.txt"));
        assert!(porcelain.contains("?? notes.txt"));
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "2"
        );

        let config = test.config().unwrap();
        let result = commit_backups(&config, "no-op", None, &test.env).unwrap();
        assert!(!result.committed);
        assert!(!result.pushed);
        assert_eq!(result.summary, "没有新的备份文件需要提交");
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "2"
        );
    }

    #[test]
    fn link_existing_repository_preserves_history_and_files() {
        let test = TestEnv::new();
        let repo = test.repo("existing");
        test.git(&repo, &["init"]);
        test.git(&repo, &["config", "--local", "user.name", "User"]);
        test.git(
            &repo,
            &["config", "--local", "user.email", "user@example.invalid"],
        );
        fs::write(repo.join("README.md"), "existing\n").unwrap();
        test.git(&repo, &["add", "--", "README.md"]);
        test.git(&repo, &["commit", "-m", "initial"]);
        let before = test.git(&repo, &["rev-parse", "HEAD"]);

        test.run(&["git-link", &path_str(&repo), "--auto-push"])
            .unwrap();
        assert_eq!(test.git(&repo, &["rev-parse", "HEAD"]), before);
        assert!(test.config().unwrap().auto_push);
        assert!(repo.join("backups").is_dir());
        let status = test.status();
        assert!(status.is_clean());
        assert_eq!(status.last_commit_subject.as_deref(), Some("initial"));
        assert!(status.remote_url.is_none());
        fs::write(repo.join("backups/dirty.json"), "dirty\n").unwrap();
        let status = test.status();
        assert!(!status.is_clean());
        assert_eq!(status.dirty_file_count, 1);
        assert_eq!(status.backup_dirty_file_count, 1);
        test.run(&["git-status"]).unwrap();
    }

    #[test]
    fn clone_commit_push_pull_and_unlink_with_local_remotes() {
        let test = TestEnv::new();
        let origin = test.root.join("origin.git");
        fs::create_dir_all(&origin).unwrap();
        test.git(&origin, &["init", "--bare"]);

        let dest1 = test.root.join("clone-one");
        test.run(&["git-clone", &path_str(&origin), &path_str(&dest1)])
            .unwrap();
        let config1 = test.config().unwrap();
        assert_eq!(config1.repo_path, path_str(&dest1));
        assert!(!config1.auto_push);
        assert_eq!(
            linked_backups_at(&test.config_path).unwrap(),
            Some(dest1.join("backups"))
        );
        let branch = test.status().branch;

        fs::write(dest1.join("backups/a.json"), "a\n").unwrap();
        test.run(&["git-backup"]).unwrap();
        assert_eq!(
            test.git(&dest1, &["rev-list", "--count", "HEAD"]).trim(),
            "1"
        );
        // No push by default, so the bare remote still has no commits.
        let bare_count = test.git(&origin, &["rev-list", "--all", "--count"]);
        assert_eq!(bare_count.trim(), "0");

        fs::write(dest1.join("backups/b.json"), "b\n").unwrap();
        test.run(&["git-backup", "--push"]).unwrap();
        let bare_files = test.git(&origin, &["ls-tree", "-r", "--name-only", &branch]);
        let mut bare_files: Vec<_> = bare_files
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        bare_files.sort();
        assert_eq!(bare_files, vec!["backups/a.json", "backups/b.json"]);

        test.run(&["git-push"]).unwrap();

        let dest2 = test.root.join("clone-two");
        test.run(&["git-clone", &path_str(&origin), &path_str(&dest2)])
            .unwrap();
        assert!(dest2.join("backups/a.json").is_file());
        assert_eq!(
            linked_backups_at(&test.config_path).unwrap(),
            Some(dest2.join("backups"))
        );
        fs::write(dest2.join("backups/c.json"), "c\n").unwrap();
        test.run(&["git-backup", "--push"]).unwrap();

        test.run(&["git-clone", &path_str(&origin), &path_str(&dest1)])
            .unwrap_err();

        test.run(&["git-link", &path_str(&dest1)]).unwrap();
        test.run(&["git-pull"]).unwrap();
        assert!(dest1.join("backups/c.json").is_file());

        // Pull is fast-forward only: a divergent local commit must fail.
        fs::write(dest2.join("backups/d.json"), "d\n").unwrap();
        test.run(&["git-link", &path_str(&dest2)]).unwrap();
        test.run(&["git-backup", "--push"]).unwrap();
        test.run(&["git-link", &path_str(&dest1)]).unwrap();
        fs::write(dest1.join("backups/e.json"), "e\n").unwrap();
        test.run(&["git-backup"]).unwrap();
        let before_failed_pull = test.git(&dest1, &["rev-parse", "HEAD"]);
        let error = test.run(&["git-pull"]).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.to_lowercase().contains("fast-forward"), "{message}");
        assert_eq!(test.git(&dest1, &["rev-parse", "HEAD"]), before_failed_pull);
        assert!(!dest1.join("backups/d.json").exists());

        test.run(&["git-unlink"]).unwrap();
        assert!(test.config().is_none());
        assert_eq!(linked_backups_at(&test.config_path).unwrap(), None);
        assert!(dest1.join("backups/e.json").is_file());
        assert!(test.run(&["git-status"]).is_err());
    }

    #[test]
    fn push_and_pull_require_origin_and_backup_reports_remote_failure_after_commit() {
        let test = TestEnv::new();
        let repo = test.repo("local-only");
        test.run(&["git-link", &path_str(&repo)]).unwrap();

        let push_error = test.run(&["git-push"]).unwrap_err();
        assert!(format!("{push_error:#}").contains("remote"));
        let pull_error = test.run(&["git-pull"]).unwrap_err();
        assert!(format!("{pull_error:#}").contains("remote"));

        fs::write(repo.join("backups/one.json"), "one\n").unwrap();
        let result = commit_backups(
            &test.config().unwrap(),
            "commit and fail push",
            Some(true),
            &test.env,
        )
        .unwrap();
        assert!(result.committed);
        assert!(!result.pushed);
        assert!(result.push_summary.is_some());
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "2"
        );

        // A local (non-network) remote that does not exist makes push fail,
        // but the local commit must remain intact.
        test.git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                &path_str(&test.root.join("missing.git")),
            ],
        );
        fs::write(repo.join("backups/two.json"), "two\n").unwrap();
        let result =
            commit_backups(&test.config().unwrap(), "commit two", Some(true), &test.env).unwrap();
        assert!(result.committed);
        assert!(!result.pushed);
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "3"
        );
    }

    #[test]
    fn config_roundtrip_redaction_and_validation() {
        let test = TestEnv::new();
        assert_eq!(linked_backups_at(&test.config_path).unwrap(), None);

        let config = GitBackupConfig {
            repo_path: path_str(&test.root.join("repo")),
            backups_subdirectory: "backups".into(),
            auto_commit: true,
            auto_push: false,
        };
        save_config_at(&test.config_path, Some(&config)).unwrap();
        assert_eq!(test.config().unwrap(), config);
        assert_eq!(
            linked_backups_at(&test.config_path).unwrap(),
            Some(test.root.join("repo/backups"))
        );
        save_config_at(&test.config_path, None).unwrap();
        assert_eq!(linked_backups_at(&test.config_path).unwrap(), None);
        save_config_at(&test.config_path, None).unwrap();

        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(home) = home {
            assert_eq!(
                expand_tilde_path(Path::new("~/tilde-repo")),
                home.join("tilde-repo")
            );
            assert_eq!(expand_tilde_path(Path::new("~")), home);
        }
        assert_eq!(
            expand_tilde_path(Path::new("~other/repo")),
            PathBuf::from("~other/repo")
        );
        let custom = GitBackupConfig {
            repo_path: path_str(&test.root.join("tilde-repo")),
            backups_subdirectory: "nested/backups".into(),
            auto_commit: true,
            auto_push: false,
        };
        save_config_at(&test.config_path, Some(&custom)).unwrap();
        assert_eq!(
            linked_backups_at(&test.config_path).unwrap(),
            Some(test.root.join("tilde-repo/nested/backups"))
        );

        for invalid in [
            "",
            "/tmp/backups",
            "../backups",
            "backups/../x",
            ".git",
            "a/.git/b",
        ] {
            let mut bad = config.clone();
            bad.backups_subdirectory = invalid.into();
            assert!(bad.validate().is_err(), "expected invalid: {invalid}");
            assert!(save_config_at(&test.config_path, Some(&bad)).is_err());
        }

        let redacted = sanitize_credentials(
            "fatal: Authentication failed for 'https://user:secret@github.com/you/repo.git' and https://token123@example.com/x.git",
        );
        assert!(!redacted.contains("secret"));
        assert!(!redacted.contains("token123"));
        assert!(!redacted.contains("user:"));
        assert!(redacted.contains("***@github.com/you/repo.git"));
        assert!(redacted.contains("***@example.com/x.git"));
        assert_eq!(
            sanitize_credentials("git@github.com:you/repo.git"),
            "git@github.com:you/repo.git"
        );

        let repo = test.repo("credential-status");
        test.git(&repo, &["init"]);
        test.git(&repo, &["config", "--local", "user.name", "User"]);
        test.git(
            &repo,
            &["config", "--local", "user.email", "user@example.invalid"],
        );
        fs::write(repo.join("file.txt"), "x\n").unwrap();
        test.git(&repo, &["add", "--", "file.txt"]);
        test.git(&repo, &["commit", "-m", "initial"]);
        test.git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://user:secret@example.invalid/repo.git",
            ],
        );
        let status_config = GitBackupConfig {
            repo_path: path_str(&repo),
            ..GitBackupConfig::default()
        };
        let status = status_for(&status_config, &test.env).unwrap();
        assert!(status.has_remote());
        let remote = status.remote_url.unwrap();
        assert!(!remote.contains("secret"));
        assert!(!remote.contains("user:"));
        assert!(remote.contains("example.invalid"));
    }

    #[test]
    fn cli_argument_errors_are_non_destructive() {
        let test = TestEnv::new();
        assert!(test.run(&[]).is_err());
        assert!(test.run(&["git-nope"]).is_err());
        assert!(test.run(&["git-link"]).is_err());
        assert!(test.run(&["git-link", "--bogus"]).is_err());
        assert!(test.run(&["git-clone", "only-one"]).is_err());
        assert!(test.run(&["git-status"]).is_err());
        assert!(test.run(&["git-backup"]).is_err());
        assert!(test.run(&["git-backup", "--bogus"]).is_err());
        assert!(test.run(&["git-backup", "--push", "--local-only"]).is_err());
        test.run(&["git-unlink"]).unwrap();
        assert!(test.config().is_none());
    }

    #[test]
    fn sanitize_credentials_edge_cases_and_command_errors() {
        let input = concat!(
            "clone 'https://user:s3cr3t@example.com/a.git', ",
            "retry https://tok123@example.org/b.git; ",
            "password-with-at https://user:p@ssw0rd@example.net/c.git ",
            "ipv6 https://user:passwd@[::1]:8080/d.git"
        );
        let redacted = sanitize_credentials(input);
        for secret in ["s3cr3t", "tok123", "p@ssw0rd", "passwd", "user:"] {
            assert!(!redacted.contains(secret), "leaked {secret}: {redacted}");
        }
        for expected in [
            "https://***@example.com/a.git",
            "https://***@example.org/b.git",
            "https://***@example.net/c.git",
            "https://***@[::1]:8080/d.git",
        ] {
            assert!(
                redacted.contains(expected),
                "missing {expected}: {redacted}"
            );
        }
        assert_eq!(
            sanitize_credentials("https://example.com/a.git"),
            "https://example.com/a.git"
        );
        assert_eq!(
            sanitize_credentials("git@github.com:you/repo.git"),
            "git@github.com:you/repo.git"
        );
        assert_eq!(sanitize_credentials("git://host/path"), "git://host/path");

        let raw = RawOutput {
            stdout: "token https://user:stdout-secret@example.com/repo.git\n".into(),
            stderr: "fatal: unable to access 'https://user:stderr-secret@example.com/repo.git/'"
                .into(),
            exit_code: 128,
        };
        let public = raw.to_public(&["clone", "https://user:arg-secret@example.com/repo.git"]);
        for secret in ["stdout-secret", "stderr-secret", "arg-secret", "user:"] {
            assert!(!public.arguments.join(" ").contains(secret));
            assert!(!public.stdout.contains(secret));
            assert!(!public.stderr.contains(secret));
        }
        assert_eq!(public.arguments[1], "https://***@example.com/repo.git");
        let error = format!(
            "{:#}",
            command_failed(
                &["clone", "https://user:arg-secret@example.com/repo.git"],
                &raw
            )
        );
        for secret in ["arg-secret", "stderr-secret", "user:"] {
            assert!(!error.contains(secret), "{error}");
        }
        assert!(error.contains("https://***@example.com/repo.git"));
    }

    #[test]
    fn sanitize_credentials_allows_legal_userinfo_punctuation() {
        let cases = [
            (
                "https://u:a,b;c)@example.org/x",
                "https://***@example.org/x",
            ),
            (
                "https://u:a'b(c),d;e@example.org/x",
                "https://***@example.org/x",
            ),
            ("https://u:a,b;c)@example.org", "https://***@example.org"),
            (
                "fatal: Authentication failed for 'https://u:a,b;c)@example.org'",
                "fatal: Authentication failed for 'https://***@example.org'",
            ),
            (
                "https://u:a,b;c)@example.org,https://v:d;e@example.net/y",
                "https://***@example.org,https://***@example.net/y",
            ),
            (
                "https://example.org,https://v:d;e@example.net/y",
                "https://example.org,https://***@example.net/y",
            ),
            (
                "ssh://git:to'ken@example.org/org/repo.git",
                "ssh://***@example.org/org/repo.git",
            ),
            (
                "(https://u:a,b;c)@example.org/x)",
                "(https://***@example.org/x)",
            ),
            (
                "https://u:p@ss,;)'@example.org/x",
                "https://***@example.org/x",
            ),
        ];
        for (input, expected) in cases {
            let sanitized = sanitize_credentials(input);
            assert_eq!(sanitized, expected, "input: {input}");
            for secret in ["a,b;c", "a'b(c)", "d;e", "to'ken", "p@ss", "u:"] {
                assert!(
                    !sanitized.contains(secret),
                    "leaked {secret} from {input}: {sanitized}"
                );
            }
        }

        let secret_url = "https://u:s3cr3t,p;w)'d@example.org/x";
        let raw = RawOutput {
            stdout: format!("output {secret_url}\n"),
            stderr: format!("fatal: unable to access '{secret_url}'"),
            exit_code: 128,
        };
        let public = raw.to_public(&["fetch", secret_url]);
        for rendered in [
            public.arguments.join(" "),
            public.stdout.clone(),
            public.stderr.clone(),
            format!("{:#}", command_failed(&["fetch", secret_url], &raw)),
        ] {
            assert!(!rendered.contains("s3cr3t"), "{rendered}");
            assert!(!rendered.contains("p;w)'d"), "{rendered}");
            assert!(!rendered.contains("u:"), "{rendered}");
            assert!(rendered.contains("https://***@example.org/x"), "{rendered}");
        }
    }

    #[test]
    fn directory_and_symlink_guards_reject_unsafe_paths() {
        let test = TestEnv::new();
        for invalid in [
            "",
            " ",
            "/abs/backups",
            "../backups",
            "a/../b",
            "./backups",
            ".",
            ".git",
            ".GIT",
            "nested/.Git/backups",
            "a/.git/b",
        ] {
            let mut config = GitBackupConfig {
                repo_path: path_str(&test.root.join("repo")),
                ..GitBackupConfig::default()
            };
            config.backups_subdirectory = invalid.into();
            assert!(config.validate().is_err(), "expected invalid: {invalid}");
            assert!(
                config.backups_directory().is_err(),
                "expected invalid path: {invalid}"
            );
        }

        let outside = test.root.join("outside");
        fs::create_dir_all(&outside).unwrap();

        // A symlinked backups directory inside an existing repository must be rejected.
        let repo = test.repo("symlinked-backups");
        test.git(&repo, &["init"]);
        std::os::unix::fs::symlink(&outside, repo.join("backups")).unwrap();
        let error = test.run(&["git-link", &path_str(&repo)]).unwrap_err();
        assert!(format!("{error:#}").contains("符号链接"));
        assert!(test.config().is_none());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        // An intermediate symlinked component of a nested backups path is rejected.
        let repo_nested = test.repo("nested-symlink");
        test.git(&repo_nested, &["init"]);
        std::os::unix::fs::symlink(&outside, repo_nested.join("nested")).unwrap();
        let nested = GitBackupConfig {
            repo_path: path_str(&repo_nested),
            backups_subdirectory: "nested/backups".into(),
            ..GitBackupConfig::default()
        };
        assert!(nested.backups_directory().is_err());
        assert!(status_for(&nested, &test.env).is_err());
        let error = commit_backups(&nested, "blocked", None, &test.env).unwrap_err();
        assert!(format!("{error:#}").contains("符号链接"));
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        // A repository path that is itself a symlink is rejected before any write.
        let real_repo = test.repo("real-repo");
        test.git(&real_repo, &["init"]);
        let linked_repo = test.root.join("linked-repo");
        std::os::unix::fs::symlink(&real_repo, &linked_repo).unwrap();
        let error = test
            .run(&["git-link", &path_str(&linked_repo)])
            .unwrap_err();
        assert!(format!("{error:#}").contains("符号链接"));
        assert!(test.config().is_none());
        assert!(!real_repo.join("backups").exists());

        // A symlinked clone destination is rejected before git clone runs.
        let origin = test.root.join("guard-origin.git");
        fs::create_dir_all(&origin).unwrap();
        test.git(&origin, &["init", "--bare"]);
        let clone_target = test.root.join("clone-target");
        fs::create_dir_all(&clone_target).unwrap();
        let clone_link = test.root.join("clone-link");
        std::os::unix::fs::symlink(&clone_target, &clone_link).unwrap();
        let error = test
            .run(&["git-clone", &path_str(&origin), &path_str(&clone_link)])
            .unwrap_err();
        assert!(format!("{error:#}").contains("符号链接"));
        assert!(test.config().is_none());
        assert_eq!(fs::read_dir(&clone_target).unwrap().count(), 0);

        // A cloned repository that ships a symlinked backups directory is rejected.
        let dirty_origin = test.repo("symlink-origin");
        test.git(&dirty_origin, &["init"]);
        test.git(&dirty_origin, &["config", "--local", "user.name", "User"]);
        test.git(
            &dirty_origin,
            &["config", "--local", "user.email", "user@example.invalid"],
        );
        fs::write(dirty_origin.join("README"), "x\n").unwrap();
        std::os::unix::fs::symlink(&outside, dirty_origin.join("backups")).unwrap();
        test.git(&dirty_origin, &["add", "--", "README", "backups"]);
        test.git(&dirty_origin, &["commit", "-m", "init"]);
        let clone_dest = test.root.join("clone-symlink-origin");
        let error = test
            .run(&[
                "git-clone",
                &path_str(&dirty_origin),
                &path_str(&clone_dest),
            ])
            .unwrap_err();
        assert!(format!("{error:#}").contains("符号链接"));
        assert!(test.config().is_none());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }

    #[test]
    fn local_only_overrides_auto_push_and_rejects_conflicting_flags() {
        let test = TestEnv::new();
        let origin = test.root.join("local-only-origin.git");
        fs::create_dir_all(&origin).unwrap();
        test.git(&origin, &["init", "--bare"]);
        let repo = test.repo("local-only-repo");
        test.run(&["git-link", &path_str(&repo), "--auto-push"])
            .unwrap();
        assert!(test.config().unwrap().auto_push);
        test.git(&repo, &["remote", "add", "origin", &path_str(&origin)]);

        fs::write(repo.join("backups/first.json"), "1\n").unwrap();
        test.run(&["git-backup", "--local-only"]).unwrap();
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "2"
        );
        assert_eq!(
            test.git(&origin, &["rev-list", "--all", "--count"]).trim(),
            "0"
        );

        fs::write(repo.join("backups/second.json"), "2\n").unwrap();
        let error = test
            .run(&["git-backup", "--push", "--local-only"])
            .unwrap_err();
        assert!(format!("{error:#}").contains("不能同时"));
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "2"
        );
        assert_eq!(
            test.git(&origin, &["rev-list", "--all", "--count"]).trim(),
            "0"
        );
        assert!(repo.join("backups/second.json").is_file());

        // Without --local-only, the configured auto-push still pushes commits.
        test.run(&["git-backup"]).unwrap();
        assert_eq!(
            test.git(&repo, &["rev-list", "--count", "HEAD"]).trim(),
            "3"
        );
        assert_eq!(
            test.git(&origin, &["rev-list", "--all", "--count"]).trim(),
            "3"
        );
        let branch = test.status().branch;
        let bare_files = test.git(&origin, &["ls-tree", "-r", "--name-only", &branch]);
        assert!(bare_files.contains("backups/first.json"));
        assert!(bare_files.contains("backups/second.json"));
    }
}
