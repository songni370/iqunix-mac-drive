use anyhow::{bail, ensure, Context, Result};
use iqunix_core::*;
use std::path::Path;

const HELP: &str = concat!(
    "iqunixctl [--device ID] devices | definitions | lookup-definition VID PID | info | selftest | dump | lighting [--brightness N] | backup FILE | restore FILE --yes | check-backup FILE\n",
    "import-definition FILE | check-definitions\n",
    "git-link DIR | git-clone REMOTE DIR | git-status | git-backup [--push] | git-commit | git-push | git-pull | git-unlink",
);

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let device_id = take_device_id(&mut args)?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    match args.as_slice() {
        [] | ["--help"] => println!("{HELP}"),
        ["devices"] => list_devices()?,
        ["definitions"] => println!("{} VIA + IQUNIX MQ80", index().len()),
        ["lookup-definition" | "import-definition" | "check-definitions", ..] => {
            definitions::cli(&args, &resources())?;
        }
        ["git-backup"] => backup_to_git(device_id.as_deref(), &["git-backup", "--local-only"])?,
        ["git-backup", "--push"] => backup_to_git(device_id.as_deref(), &args)?,
        // `git-commit` only commits changes already present in the linked backup
        // directory: it never opens a device and never pushes, even if auto-push
        // is configured on the repository.
        ["git-commit"] => git_backup::cli(&["git-backup", "--local-only"])?,
        ["git-commit", ..] => bail!("用法: iqunixctl git-commit"),
        [command, ..] if command.starts_with("git-") && *command != "git-backup" => {
            git_backup::cli(&args)?;
        }
        ["check-backup", file] => println!("{:?}", Backup::load(Path::new(file))?.device),
        ["info"]
        | ["dump"]
        | ["selftest"]
        | ["lighting"]
        | ["lighting", "--brightness", _]
        | ["backup", _]
        | ["restore", _, "--yes"] => run_device_command(device_id.as_deref(), &args)?,
        _ => bail!("命令不完整，参见 --help"),
    }
    Ok(())
}

fn take_device_id(args: &mut Vec<String>) -> Result<Option<String>> {
    if args.first().is_some_and(|arg| arg == "--device") {
        ensure!(args.len() > 1, "缺少设备 ID");
        args.remove(0);
        Ok(Some(args.remove(0)))
    } else {
        Ok(None)
    }
}

fn list_devices() -> Result<()> {
    for device in iqunix_device::discover_devices()? {
        println!(
            "{}  {}  {}",
            device.id(),
            device.display_name(),
            device.transport
        );
    }
    Ok(())
}

fn backup_to_git(device_id: Option<&str>, git_args: &[&str]) -> Result<()> {
    let directory = git_backup::linked_backups()?.context("请先链接 Git 备份仓库")?;
    let path = {
        let (_lock, mut controller) = connect(device_id)?;
        snapshot(&mut controller, false)?.archive(&directory, "Keyboard")?
    };
    println!("已保存键位与灯效（不含宏） {}", path.display());
    git_backup::cli(git_args)
}

fn run_device_command(device_id: Option<&str>, args: &[&str]) -> Result<()> {
    let (_lock, mut controller) = connect(device_id)?;
    if args == ["info"] {
        println!("{:?}", controller.info());
        return Ok(());
    }

    let include_macros = args.first() == Some(&"backup") && controller.device().is_mq80_usb();
    let current = snapshot(&mut controller, include_macros)?;
    let mut target = current.clone();

    match args {
        ["dump"] => println!("{}", serde_json::to_string(&current.keymap)?),
        ["selftest"] => {
            current.validate()?;
            println!("读取成功 {:?} 灯效 {:?}", current.device, current.lighting);
        }
        ["lighting"] => println!("{:?}", current.lighting.context("灯效不可用")?),
        ["backup", file] => current.save(Path::new(file))?,
        ["restore", file, "--yes"] => {
            target = Backup::load(Path::new(file))?;
            if target.lighting.is_none() {
                target.lighting = current.lighting;
            }
        }
        ["lighting", "--brightness", value] => {
            target.lighting.as_mut().context("灯效不可用")?.brightness = value.parse()?;
        }
        _ => unreachable!("调用方已匹配设备命令"),
    }

    if target != current {
        apply(&mut controller, &current, &target, &backups())?;
        println!("已核对键位与灯效，未写宏");
    }
    Ok(())
}
