//! Privileged install stages. Build the two binaries as the desktop user first.
#[path = "installer/service.rs"]
mod service;
#[path = "installer/stack.rs"]
mod stack;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File},
    path::Path,
    process::Command,
};

fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().with_context(|| format!("running {cmd:?}"))?;
    ensure!(status.success(), "{cmd:?}: {status}");
    Ok(())
}
fn exec(program: &str, args: &[&str]) -> Result<()> {
    run(Command::new(program).args(args))
}

const FULL: &[&str] = &["packages", "sources", "dkms", "firmware", "hal", "service"];
fn stages(args: &[String]) -> Result<Vec<&str>> {
    if args.is_empty() {
        return Ok(FULL.to_vec());
    }
    let names: Vec<_> = args.iter().map(String::as_str).collect();
    if !matches!(names.as_slice(), ["upgrade"] | ["rollback"])
        && !names.iter().all(|s| FULL.contains(s))
    {
        bail!(
            "usage: ./install.sh [upgrade | rollback | packages sources dkms firmware hal service]"
        );
    }
    Ok(names)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let stages = stages(&args)?;
    ensure!(
        nix::unistd::Uid::effective().is_root(),
        "use ./install.sh to install"
    );
    let lock = File::create("/run/gc2607-install.lock")?;
    lock.try_lock()
        .context("another camera installation is running")?;
    let src = env::var("SRC").unwrap_or_else(|_| "/usr/local/src/matebook-camera".into());
    let prefix = env::var("PREFIX").unwrap_or_else(|_| "/opt/gc2607-ipu6".into());
    ensure!(
        Path::new(&src).is_absolute()
            && Path::new(&prefix).is_absolute()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b)),
        "use absolute SRC and PREFIX paths without special characters"
    );
    for stage in stages {
        println!("==> {stage}");
        match stage {
            "packages" => stack::packages()?,
            "sources" => stack::sources(&src)?,
            "dkms" => stack::dkms(&src)?,
            "firmware" => stack::firmware(&src)?,
            "hal" => stack::hal(&src, &prefix)?,
            "service" | "upgrade" | "rollback" => service::install(stage, &prefix)?,
            _ => unreachable!(),
        }
    }
    println!("Check as desktop user: ./verify.sh (or ./verify.sh --live to turn on the camera)");
    Ok(())
}

// Drivers and udev rules are installed from the same reviewed checkout as the
// service. No arbitrary paths from the working directory are used as root.
fn config(path: &str, contents: &[u8]) -> Result<()> {
    fs::create_dir_all(Path::new(path).parent().unwrap())?;
    service::atomic_write(Path::new(path), contents, 0o644)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_separate_upgrade() {
        assert_eq!(stages(&[]).unwrap(), FULL);
        assert_eq!(stages(&["upgrade".into()]).unwrap(), ["upgrade"]);
        assert!(stages(&["dkms".into(), "upgrade".into()]).is_err());
        assert!(stages(&["rollback".into(), "unknown".into()]).is_err());
    }
}
