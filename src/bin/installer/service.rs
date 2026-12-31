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
const STATE: &str = "/var/lib/gc2607-virtual-camera";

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

// The executable and unit live on potentially different filesystems. Record
// both generations before the first rename. A restart, lost reply or process
// interruption is recoverable using only the root-owned state directory.
fn begin(state: &Path, old: Option<&Pair>, new: &Pair) -> Result<()> {
    fs::create_dir_all(state)?;
    let tmp = tempfile::tempdir_in(state)?;
    new.write(&Paths::together(tmp.path()))?;
    if let Some(pair) = old {
        let before = tmp.path().join("before");
        fs::create_dir(&before)?;
        pair.write(&Paths::together(&before))?;
    }
    fs::File::open(tmp.path())?.sync_all()?;
    fs::rename(tmp.path(), state.join("pending"))?;
    fs::File::open(state)?.sync_all()?;
    Ok(())
}
fn finish(state: &Path) -> Result<()> {
    let trash = tempfile::tempdir_in(state)?;
    fs::rename(state.join("pending"), trash.path().join("done"))?;
    fs::File::open(state)?.sync_all()?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Start {
    Fresh,
    Update,
    Restore,
}

fn recover(paths: &Paths, state: &Path, start: impl Fn(Start) -> Result<()>) -> Result<()> {
    let pending = state.join("pending");
    if !pending.try_exists()? {
        return Ok(());
    }
    let new = Pair::read(&Paths::together(&pending))?;
    let before = pending.join("before");
    let old = before
        .try_exists()?
        .then(|| Pair::read(&Paths::together(&before)))
        .transpose()?;
    // Refuse to clobber edits made after the interruption.
    for (path, mode, next, previous) in [
        (&paths.bin, 0o755, &new.bin, old.as_ref().map(|p| &p.bin)),
        (&paths.unit, 0o644, &new.unit, old.as_ref().map(|p| &p.unit)),
    ] {
        if previous.is_none() && !path.try_exists()? {
            continue;
        }
        let meta = fs::symlink_metadata(path)?;
        let data = fs::read(path)?;
        ensure!(
            meta.is_file()
                && meta.permissions().mode() & 0o7777 == mode
                && (&data == next || Some(&data) == previous),
            "unexpected change to {}; check {}",
            path.display(),
            pending.display()
        );
    }
    let (pair, kind) = if let Some(old) = old {
        (old, Start::Restore)
    } else {
        (new, Start::Fresh)
    };
    pair.write(paths)?;
    start(kind)?;
    ensure!(
        Pair::read(paths)? == pair,
        "service files changed during recovery"
    );
    finish(state)
}

fn switch(
    paths: &Paths,
    state: &Path,
    new: &Pair,
    kind: Start,
    start: impl Fn(Start) -> Result<()>,
) -> Result<()> {
    let old = if kind == Start::Fresh {
        None
    } else {
        let old = Pair::read(paths)?;
        old.backup(&state.join("original"))?;
        Some(old)
    };
    begin(state, old.as_ref(), new)?;
    if let Err(err) = new.write(paths).and_then(|_| start(kind)) {
        if old.is_none() {
            return Err(err);
        }
        eprintln!("Update failed ({err:#}); restoring previous service");
        recover(paths, state, start)
            .context("rollback failed; check journalctl -u gc2607-virtual-camera")?;
        bail!("restored previous service after failed update: {err:#}");
    }
    ensure!(
        Pair::read(paths)? == *new,
        "service files changed while restarting"
    );
    finish(state)
}

fn raw_nodes(dir: &Path) -> Result<Option<fs::ReadDir>> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(Some(entries)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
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
    let Some(nodes) = raw_nodes(Path::new("/sys/class/video4linux"))? else {
        return Ok(());
    };
    for entry in nodes {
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

fn running() -> Result<bool> {
    Ok(Command::new("systemctl")
        .args(["is-active", "--quiet", UNIT])
        .status()?
        .success())
}
fn restart(kind: Start) -> Result<()> {
    use std::time::{Duration, Instant};
    exec("systemctl", &["daemon-reload"])?;
    if kind == Start::Fresh {
        exec("systemctl", &["enable", UNIT])?;
    }
    if kind == Start::Restore {
        exec("systemctl", &["reset-failed", UNIT])?;
    }
    exec("systemctl", &["restart", UNIT])?;
    // Legacy units are Type=simple: successful systemctl alone doesn't say
    // the old writer really attached. Reading sysfs does not open the camera.
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if fs::read_to_string("/sys/class/video4linux/video60/state")
            .is_ok_and(|s| s.trim() == "capture")
            && running()?
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    bail!("no active writer on /dev/video60 within 15 seconds")
}

pub fn install(stage: &str, prefix: &str) -> Result<()> {
    let paths = Paths {
        bin: Path::new("/usr/local/bin").join(BIN),
        unit: Path::new("/etc/systemd/system").join(UNIT),
    };
    let state = Path::new(STATE);
    recover(&paths, state, restart).context("recover interrupted camera install")?;
    let backup = state.join("original");
    let pair = if stage == "rollback" {
        Pair::read(&Paths::together(&backup)).context("no original service backup")?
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
            running()?,
            "upgrade expects a running service; use service for first installation"
        );
    }
    if stage == "service" {
        system_config()?;
        fs::create_dir_all("/usr/local/bin")?;
        if !paths.bin.try_exists()? && !paths.unit.try_exists()? {
            println!(
                "Reboot once after installing firmware or DKMS, even if the first start fails."
            );
            return switch(&paths, state, &pair, Start::Fresh, restart);
        }
    }
    let kind = if stage == "rollback" {
        Start::Restore
    } else {
        Start::Update
    };
    switch(&paths, state, &pair, kind, restart)?;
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
    fn no_class_before_module_load() {
        let dir = tempfile::tempdir().unwrap();
        assert!(raw_nodes(&dir.path().join("missing")).unwrap().is_none());
        let file = dir.path().join("file");
        fs::write(&file, []).unwrap();
        assert!(raw_nodes(&file).is_err());
    }
    #[test]
    fn recovery_after_first_rename() {
        for fresh in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let state = dir.path();
            let paths = Paths::together(state);
            let old = example(1);
            let next = example(2);
            if !fresh {
                old.write(&paths).unwrap();
            }
            begin(state, (!fresh).then_some(&old), &next).unwrap();
            atomic_write(&paths.bin, &next.bin, 0o755).unwrap();
            let target = if fresh { &next } else { &old };
            recover(&paths, state, |kind| {
                assert_eq!(kind, if fresh { Start::Fresh } else { Start::Restore });
                assert_eq!(&Pair::read(&paths)?, target);
                Ok(())
            })
            .unwrap();
            assert!(!state.join("pending").exists());
            recover(&paths, state, |_| panic!("repeated recovery")).unwrap();
        }
    }
    #[test]
    fn recovery_preserves_an_external_edit() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::together(dir.path());
        begin(dir.path(), Some(&example(1)), &example(2)).unwrap();
        example(3).write(&paths).unwrap();
        assert!(recover(&paths, dir.path(), |_| panic!()).is_err());
        assert_eq!(Pair::read(&paths).unwrap(), example(3));
    }
    #[test]
    fn rollback_restores_running_pair_and_preserves_first_backup() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::together(dir.path());
        let backup = dir.path().join("original");
        example(1).write(&paths).unwrap();
        switch(&paths, dir.path(), &example(2), Start::Update, |_| Ok(())).unwrap();
        let attempts = Cell::new(0);
        let err = switch(&paths, dir.path(), &example(3), Start::Update, |kind| {
            let n = attempts.get();
            attempts.set(n + 1);
            assert_eq!(
                kind,
                if n == 0 {
                    Start::Update
                } else {
                    Start::Restore
                }
            );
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
        switch(&paths, dir.path(), &original, Start::Restore, |_| Ok(())).unwrap();
        assert_eq!(Pair::read(&paths).unwrap(), original);
    }
}
