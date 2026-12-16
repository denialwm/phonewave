//! The options before the command (`wallpaper-depth [OPTIONS] COMMAND ...`),
//! for development:
//!
//! - `--models DIR`: the models, in place of the installed ones
//! - `--gpu NAME`: the Vulkan GPU whose name contains NAME
//! - `--tex f16|f32|off`: the GEMM operand textures (f16 by default), or the
//!   buffer kernels
//! - `--no-fuse`: no graph rewrites; `--no-lazy`: every node's result kept
//!   (node checks need it)
//! - `--verbose`, `--trace`: plan and timing detail; one dispatch per node
//! - `--profile-top N`: the slowest N nodes in `profile` (30)
//! - `--dump DIR`: the mask's inputs and logits as files in DIR

use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Result, bail};

#[derive(Default)]
pub struct Opts {
    pub models: Option<PathBuf>,
    pub gpu: Option<String>,
    pub tex: Option<String>,
    pub no_fuse: bool,
    pub no_lazy: bool,
    pub verbose: bool,
    pub trace: bool,
    pub profile_top: Option<usize>,
    pub dump: Option<PathBuf>,
}

static OPTS: OnceLock<Opts> = OnceLock::new();

/// The options in effect: none until `parse` ran.
pub fn get() -> &'static Opts {
    OPTS.get_or_init(Opts::default)
}

/// Takes the options off the front of `args` (after the program name).
pub fn parse(args: &mut Vec<String>) -> Result<()> {
    let mut o = Opts::default();
    while args.get(1).is_some_and(|a| a.starts_with("--")) {
        let flag = args.remove(1);
        let mut value = || -> Result<String> {
            if args.len() < 2 {
                bail!("{flag} needs a value");
            }
            Ok(args.remove(1))
        };
        match flag.as_str() {
            "--models" => o.models = Some(value()?.into()),
            "--gpu" => o.gpu = Some(value()?),
            "--tex" => o.tex = Some(value()?),
            "--dump" => o.dump = Some(value()?.into()),
            "--profile-top" => o.profile_top = Some(value()?.parse()?),
            "--no-fuse" => o.no_fuse = true,
            "--no-lazy" => o.no_lazy = true,
            "--verbose" => o.verbose = true,
            "--trace" => o.trace = true,
            _ => bail!("unknown option {flag}"),
        }
    }
    if OPTS.set(o).is_err() {
        bail!("options parsed twice");
    }
    Ok(())
}
