# Huawei MateBook X Pro 2024 — Ubuntu webcam

The built-in GC2607 (Intel IPU6) runs on demand at up to **1080p · 30 fps**.

## First install

Use Ubuntu 26.10 with PipeWire, WirePlumber and dracut. On 26.04, install [Rust 1.94+](https://rustup.rs/) first.
With Secure Boot enabled, sign DKMS modules with an enrolled key.

This installs drivers and firmware and makes the camera available to all local users.

```sh
cd ~ && sudo apt update && sudo apt install -y git &&
git clone https://github.com/onebany/matebook-x-pro-2024-camera.git &&
./matebook-x-pro-2024-camera/install.sh
```

**Reboot once**, then select **GC2607 Virtual Camera** in your app.
To test without saving images, run `~/matebook-x-pro-2024-camera/verify.sh --live`.

## Update the service only

Close camera apps first. This leaves drivers and firmware untouched.

```sh
cd ~/matebook-x-pro-2024-camera && git pull --ff-only && ./install.sh upgrade && ./verify.sh
```

If the check reports a resolution mismatch, run `systemctl --user restart wireplumber` outside calls, then reopen the app.

[Settings, rollback and troubleshooting](docs/guide.md) · [GPL-2.0-or-later](LICENSE)
