mod bench;
mod config;
mod frame;
mod loopback;
mod service;
mod stream;
mod verify;

use anyhow::{Result, bail};
use config::Config;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    if args.is_empty() {
        let cfg = Config::load()?;
        let signals = loopback::signals()?;
        gst::init()?;
        return service::serve(&cfg, loopback::Loopback::open(&cfg, signals)?);
    }
    gst::init()?;
    match args.as_slice() {
        ["--selftest"] => verify::selftest(Config::load()?),
        ["--bench"] => bench::run(&Config::load()?),
        ["--verify"] => verify::status(false),
        ["--verify", "--live"] => verify::status(true),
        ["--version"] => {
            println!("gc2607-virtual-camera {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!(
            "usage: gc2607-virtual-camera [--selftest | --bench | --verify [--live] | --version]"
        ),
    }
}
