//! Offline recovery for trusted site-method backups. Constrain this process.
use compression_formats::{
    FormatLimits, Result,
    audio::{FLAC, Flac, PCM_DELTA, PcmDelta},
    drawing::{FACETS, FacetDelta},
    images::{ExactJpeg, JPEG},
};
use custom_compression::{Engine, cli};

fn main() -> Result<std::process::ExitCode> {
    let limits = FormatLimits::default();
    let mut engine = Engine::default();
    engine.register_codec(JPEG, ExactJpeg::new(limits))?;
    engine.register_codec(FLAC, Flac::reader(limits))?;
    engine.register_transform(FACETS, FacetDelta)?;
    engine.register_transform(PCM_DELTA, PcmDelta::reader())?;
    Ok(cli::execute(engine))
}
