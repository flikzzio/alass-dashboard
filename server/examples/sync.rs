//! Re-times one subtitle without the server: `cargo run --example sync -- VIDEO SUBTITLE [OUTPUT]`.
//! The tools and folders come from the same environment variables the server uses.

use alass_dashboard::{
    config::Config,
    engine::{run::Ctx, sync},
    srt,
};
use anyhow::Context;
use std::{fs, path::Path};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [video, subtitle, output @ ..] = args.as_slice() else { anyhow::bail!("usage: sync VIDEO SUBTITLE [OUTPUT]") };
    alass_dashboard::use_ring();
    let config = Config::from_env()?;
    let tmp = tempfile::tempdir()?;
    let ctx = Ctx {
        tools: &config.tools,
        speech: config.speech.as_ref(),
        models: &config.config_dir.join("models"),
        cache: &config.config_dir.join("cache"),
        tmp: tmp.path(),
        asked: 0,
        cancel: Default::default(),
        note: &|line| eprintln!("{line}"),
        progress: &|p| eprintln!("{:.0}%", p * 100.0),
    };
    let file = fs::read(subtitle)?;
    let cues = srt::parse(&srt::decode(&file));
    let report = sync::sync(&ctx, Path::new(video), Path::new(subtitle), &cues)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if let (Some(cues), Some(output)) = (&report.cues, output.first()) {
        fs::write(output, srt::retime(&file, cues).context("the new times don't fit the file")?)?;
    }
    Ok(())
}
