//! Reproduce the known-good external GC2607 driver, tuning and Intel stack.
use super::{config, exec, run};
use anyhow::{Context, Result, ensure};
use std::{env, fs, os::unix::fs::symlink, path::Path, process::Command};

fn kernel() -> Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/osrelease")?
        .trim()
        .into())
}

pub fn packages() -> Result<()> {
    // DKMS calls zstd on Ubuntu's generic kernel. GStreamer VA headers live in
    // plugins-extra; the broader plugins-bad development package pulls in OpenCV.
    let packages = "git rsync acl build-essential dkms zstd cmake ninja-build pkg-config \
        automake autoconf libtool v4l-utils v4l2loopback-dkms libgstreamer1.0-dev \
        libgstreamer-plugins-base1.0-dev libgstreamer-plugins-extra1.0-dev \
        gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-tools \
        gstreamer1.0-pipewire libexpat1-dev libdrm-dev libva-dev libssl-dev pciutils pipewire-bin";
    run(Command::new("apt-get")
        .args(["install", "-y", "--no-install-recommends"])
        .args(packages.split_ascii_whitespace())
        .arg(format!("linux-headers-{}", kernel()?)))
}

fn fetch(url: &str, commit: &str, path: &str) -> Result<()> {
    if Path::new(path).join(".git").is_dir() {
        exec("git", &["-C", path, "fetch", "-q", "origin"])?;
    } else {
        exec("git", &["clone", "-q", url, path])?;
    }
    exec("git", &["-C", path, "checkout", "-q", commit])
}

pub fn sources(src: &str) -> Result<()> {
    fs::create_dir_all(src)?;
    let bringup = format!("{src}/gc2607-camera-linux");
    fetch(
        "https://github.com/AlexDaichendt/gc2607-camera-linux.git",
        "5febb7200c3b2b8414839b1645e0bb8210cf1999",
        &bringup,
    )?;
    exec(
        "git",
        &[
            "-C",
            &bringup,
            "submodule",
            "update",
            "--init",
            "--recursive",
            "-q",
        ],
    )?;
    fetch(
        "https://github.com/intel/ipu6-camera-bins.git",
        "30e87664829782811a765b0ca9eea3a878a7ff29",
        &format!("{src}/ipu6-camera-bins"),
    )?;
    fetch(
        "https://github.com/intel/icamerasrc.git",
        "7517af78f49a18dde6de86042055aa14ebe6d184",
        &format!("{src}/icamerasrc"),
    )?;
    let hal = format!("{bringup}/third_party/ipu6-camera-hal");
    let mut patches = fs::read_dir(format!("{bringup}/patches/hal"))?
        .map(|p| p.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    patches.sort();
    for patch in patches
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "patch"))
    {
        let mut git = Command::new("git");
        git.args(["-C", &hal, "apply"]).arg(patch);
        if !Command::new("git")
            .args(["-C", &hal, "apply", "--reverse", "--check"])
            .arg(patch)
            .output()?
            .status
            .success()
        {
            run(&mut git)?;
        }
    }
    exec(&format!("{bringup}/scripts/install-hal-assets.sh"), &[&hal])
}

fn version(text: &str) -> Result<&str> {
    let v = text
        .lines()
        .find_map(|s| s.strip_prefix("PACKAGE_VERSION="))
        .context("missing DKMS version")?
        .trim_matches('"');
    ensure!(
        !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
        "unexpected DKMS version"
    );
    Ok(v)
}

pub fn dkms(src: &str) -> Result<()> {
    for (name, dir) in [
        ("gc2607", "gc2607-kernel"),
        ("ipu-bridge-gc2607", "ipu-bridge-gc2607"),
        ("ipu6-drivers", "third_party/ipu6-drivers"),
    ] {
        let from = format!("{src}/gc2607-camera-linux/{dir}/");
        let conf = fs::read_to_string(format!("{from}dkms.conf"))?;
        let v = version(&conf)?;
        let spec = format!("{name}/{v}");
        let to = format!("/usr/src/{name}-{v}");
        if Path::new("/var/lib/dkms").join(&spec).exists() {
            exec("dkms", &["remove", &spec, "--all"])?;
        }
        if Path::new(&to).is_symlink() {
            fs::remove_file(&to)?;
        }
        exec(
            "rsync",
            &["-a", "--delete", "--exclude=.git", &from, &format!("{to}/")],
        )?;
        exec("dkms", &["add", &spec])?;
        exec("dkms", &["install", &spec])?;
    }
    exec("depmod", &["-a"])?;
    config(
        "/etc/udev/rules.d/70-ipu6-psys.rules",
        include_bytes!("../../../system/70-ipu6-psys.rules"),
    )
}

// Never transfer a source directory's owner or mode onto /usr/lib or /usr/include.
fn copy_children(from: &Path, to: &Path, libraries: bool) -> Result<()> {
    fs::create_dir_all(to)?;
    let mut copy = Command::new("cp");
    copy.args(["-RP", "--preserve=mode", "-t"])
        .arg(to)
        .arg("--");
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if !libraries || entry.file_name().as_encoded_bytes().starts_with(b"lib") {
            copy.arg(entry.path());
        }
    }
    run(&mut copy)
}

pub fn firmware(src: &str) -> Result<()> {
    let bins = format!("{src}/ipu6-camera-bins");
    fs::create_dir_all("/lib/firmware/intel/ipu")?;
    for item in fs::read_dir(format!("{bins}/lib/firmware/intel/ipu"))? {
        let path = item?.path();
        if path.extension().is_some_and(|e| e == "bin") {
            run(Command::new("install")
                .arg("-m644")
                .arg(path)
                .arg("/lib/firmware/intel/ipu/"))?;
        }
    }
    config(
        "/etc/dracut.conf.d/90-ipu6-firmware.conf",
        include_bytes!("../../../system/90-ipu6-firmware.conf"),
    )?;
    let libs = Path::new(&bins).join("lib");
    for entry in fs::read_dir(&libs)? {
        let name = entry?.file_name();
        let file = name.to_string_lossy();
        if file.starts_with("lib")
            && let Some((base, _)) = file.split_once(".so.")
        {
            let link = libs.join(format!("{base}.so"));
            if link.is_symlink() {
                fs::remove_file(&link)?;
            }
            symlink(&name, link)?;
        }
    }
    for dir in ["lib", "include", "lib/pkgconfig"] {
        copy_children(
            &Path::new(&bins).join(dir),
            &Path::new("/usr").join(dir),
            dir == "lib",
        )?;
    }
    exec("ldconfig", &[])?;
    exec("update-initramfs", &["-u"])
}

pub fn hal(src: &str, prefix: &str) -> Result<()> {
    let jobs = env::var("JOBS").unwrap_or_else(|_| {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .to_string()
    });
    let hal = format!("{src}/gc2607-camera-linux/third_party/ipu6-camera-hal");
    let build = format!("{hal}/build-gc2607");
    exec(
        "cmake",
        &[
            "-S",
            &hal,
            "-B",
            &build,
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
            "-DIPU_VER=ipu6epmtl",
            "-DUSE_PG_LITE_PIPE=ON",
            "-DBUILD_CAMHAL_PLUGIN=ON",
            "-DBUILD_CAMHAL_ADAPTOR=ON",
            &format!("-DCMAKE_INSTALL_PREFIX={prefix}"),
            "-DCMAKE_POLICY_VERSION_MINIMUM=3.5",
        ],
    )?;
    exec("cmake", &["--build", &build, "-j", &jobs])?;
    exec("cmake", &["--install", &build])?;
    let plugin = format!("{src}/icamerasrc");
    let build_plugin = |name: &str, args: &[&str]| {
        run(Command::new(name)
            .current_dir(&plugin)
            .env("CHROME_SLIM_CAMHAL", "ON")
            .env("PKG_CONFIG_PATH", format!("{prefix}/lib/pkgconfig"))
            .args(args))
    };
    if !Path::new(&plugin).join("configure").exists() {
        build_plugin("./autogen.sh", &[])?;
    }
    build_plugin(
        "./configure",
        &[&format!("--prefix={prefix}"), "--enable-gstdrmformat=yes"],
    )?;
    build_plugin("make", &["-j", &jobs])?;
    build_plugin("make", &["install"])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_dir_mode_is_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        fs::set_permissions(a.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(b.path(), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(a.path().join("libfoo.so.1"), b"test").unwrap();
        symlink("libfoo.so.1", a.path().join("libfoo.so")).unwrap();
        fs::create_dir(a.path().join("firmware")).unwrap();
        copy_children(a.path(), b.path(), true).unwrap();
        assert_eq!(
            fs::metadata(b.path()).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(b.path().join("libfoo.so").is_symlink());
        assert!(!b.path().join("firmware").exists());
    }
    #[test]
    fn pinned_dkms_syntax() {
        assert_eq!(version("#\nPACKAGE_VERSION=\"0.3.1\"\n").unwrap(), "0.3.1");
        assert_eq!(version("PACKAGE_VERSION=0.0.0").unwrap(), "0.0.0");
        assert!(version("PACKAGE_VERSION=../../").is_err());
    }
}
