use super::{config, exec};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const BIN: &str = "gc2607-virtual-camera";
const UNIT: &str = "gc2607-virtual-camera.service";
const BACKUP: &str = "/var/lib/gc2607-virtual-camera/original";

pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("destination has no parent")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .with_context(|| format!("installing {}", path.display()))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

struct Paths {
    bin: PathBuf,
    unit: PathBuf,
}
impl Paths {
    fn together(dir: &Path) -> Self {
        Self {
            bin: dir.join(BIN),
            unit: dir.join(UNIT),
        }
    }
}

#[derive(Debug, PartialEq)]
struct Pair {
    bin: Vec<u8>,
    unit: Vec<u8>,
}
impl Pair {
    fn read(paths: &Paths) -> Result<Self> {
        for (path, mode) in [(&paths.bin, 0o755), (&paths.unit, 0o644)] {
            let meta = fs::symlink_metadata(path).with_context(|| path.display().to_string())?;
            ensure!(
                meta.is_file() && meta.permissions().mode() & 0o7777 == mode,
                "expected regular file mode {mode:o} at {}",
                path.display()
            );
        }
        Ok(Self {
            bin: fs::read(&paths.bin)?,
            unit: fs::read(&paths.unit)?,
        })
    }
    fn write(&self, paths: &Paths) -> Result<()> {
        atomic_write(&paths.bin, &self.bin, 0o755)?;
        atomic_write(&paths.unit, &self.unit, 0o644)?;
        ensure!(
            Pair::read(paths)? == *self,
            "installed files differ from source"
        );
        Ok(())
    }
    fn backup(&self, dir: &Path) -> Result<()> {
        if dir.try_exists()? {
            Pair::read(&Paths::together(dir))?;
            return Ok(());
        }
        let parent = dir.parent().unwrap();
        fs::create_dir_all(parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        self.write(&Paths::together(temp.path()))?;
        fs::rename(temp.path(), dir)?;
        fs::File::open(parent)?.sync_all()?;
        println!("Saved original service in {}", dir.display());
        Ok(())
    }
}

// Save the initial working installation once. On a later failed update,
// restore the immediate predecessor, not the potentially much older backup.
fn switch(
    paths: &Paths,
    backup: &Path,
    new: &Pair,
    restart: impl Fn() -> Result<()>,
) -> Result<()> {
    let old = Pair::read(paths)?;
    old.backup(backup)?;
    if let Err(err) = new.write(paths).and_then(|_| restart()) {
        eprintln!("Update failed ({err:#}); restoring previous service");
        old.write(paths)
            .and_then(|_| restart())
            .context("rollback failed; check journalctl -u gc2607-virtual-camera")?;
        bail!("restored previous service after failed update: {err:#}");
    }
    Ok(())
}

fn system_config() -> Result<()> {
    config(
        "/etc/modprobe.d/gc2607-v4l2loopback.conf",
        include_bytes!("../../../system/gc2607-v4l2loopback.conf"),
    )?;
    config(
        "/etc/udev/rules.d/72-gc2607-virtual-camera.rules",
        include_bytes!("../../../system/72-gc2607-virtual-camera.rules"),
    )?;
    config(
        "/etc/tmpfiles.d/gc2607-camera.conf",
        include_bytes!("../../../system/gc2607-camera.conf"),
    )?;
    config(
        "/etc/wireplumber/wireplumber.conf.d/50-gc2607-virtual-camera.conf",
        include_bytes!("../../../system/50-gc2607-virtual-camera.conf"),
    )?;
    exec(
        "systemd-tmpfiles",
        &["--create", "/etc/tmpfiles.d/gc2607-camera.conf"],
    )?;
    exec("udevadm", &["control", "--reload"])?;
    exec(
        "udevadm",
        &[
            "trigger",
            "--settle",
            "--subsystem-match=video4linux",
            "--subsystem-match=misc",
        ],
    )?;
    for entry in fs::read_dir("/sys/class/video4linux")? {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b"video")
            && fs::read_to_string(entry.path().join("name"))?.starts_with("Intel IPU6")
        {
            exec(
                "setfacl",
                &["-b", &format!("/dev/{}", name.to_string_lossy())],
            )?;
        }
    }
    Ok(())
}

fn restart() -> Result<()> {
    exec("systemctl", &["daemon-reload"])?;
    exec("systemctl", &["restart", UNIT])
}

pub fn install(stage: &str, prefix: &str) -> Result<()> {
    let paths = Paths {
        bin: Path::new("/usr/local/bin").join(BIN),
        unit: Path::new("/etc/systemd/system").join(UNIT),
    };
    let backup = Path::new(BACKUP);
    let pair = if stage == "rollback" {
        Pair::read(&Paths::together(backup)).context("no original service backup")?
    } else {
        ensure!(
            Path::new(prefix)
                .join("lib/gstreamer-1.0/libgsticamerasrc.so")
                .is_file(),
            "missing icamerasrc; install the external stack first"
        );
        Pair {
            bin: fs::read(env::current_exe()?.with_file_name(BIN))?,
            unit: include_str!("../../../system/gc2607-virtual-camera.service")
                .replace("/opt/gc2607-ipu6", prefix)
                .into_bytes(),
        }
    };
    if stage == "upgrade" {
        ensure!(
            Command::new("systemctl")
                .args(["is-active", "--quiet", UNIT])
                .status()?
                .success(),
            "upgrade expects a running service; use service for first installation"
        );
    }
    if stage == "service" {
        system_config()?;
        fs::create_dir_all("/usr/local/bin")?;
        if !paths.bin.try_exists()? && !paths.unit.try_exists()? {
            pair.write(&paths)?;
            exec("systemctl", &["daemon-reload"])?;
            exec("systemctl", &["enable", UNIT])?;
            println!(
                "Reboot once after installing firmware or DKMS, even if the first start fails."
            );
            return exec("systemctl", &["restart", UNIT]);
        }
    }
    switch(&paths, backup, &pair, restart)?;
    if stage == "service" {
        exec("systemctl", &["enable", UNIT])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn example(v: u8) -> Pair {
        Pair {
            bin: vec![v; 9],
            unit: vec![v; 4],
        }
    }
    #[test]
    fn rollback_restores_running_pair_and_preserves_first_backup() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::together(dir.path());
        let backup = dir.path().join("original");
        example(1).write(&paths).unwrap();
        switch(&paths, &backup, &example(2), || Ok(())).unwrap();
        let attempts = Cell::new(0);
        let err = switch(&paths, &backup, &example(3), || {
            let n = attempts.get();
            attempts.set(n + 1);
            assert_eq!(Pair::read(&paths)?, example(if n == 0 { 3 } else { 2 }));
            if n == 0 {
                bail!("startup failed");
            }
            Ok(())
        });
        assert!(err.is_err());
        assert_eq!(attempts.get(), 2);
        assert_eq!(Pair::read(&paths).unwrap(), example(2));
        let original = Pair::read(&Paths::together(&backup)).unwrap();
        assert_eq!(original, example(1));
        switch(&paths, &backup, &original, || Ok(())).unwrap();
        assert_eq!(Pair::read(&paths).unwrap(), original);
    }
}
