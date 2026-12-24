mod fit;
mod gaussian;
mod measure;
mod picture;
mod simd;
mod spectrum;
mod stream;
mod synth;

use anyhow::{Context, Result, bail};
use std::path::Path;

use crate::target_quality::Cleanup;

pub const PREFIX: &str = "grain_";

pub struct Chunk<'a> {
    pub path: &'a Path,
    pub key: &'a str,
    /// The encoder's input.
    pub reference: &'a Path,
    /// Where the chunk starts in the video.
    pub first_frame: u64,
    pub work_dir: &'a Path,
    pub threads: usize,
    pub stem: &'a str,
}

/// Adds the film grain a finished chunk lost as synthesis; returns the chunk's new size.
pub fn restore(chunk: &Chunk) -> Result<u64> {
    let grained = chunk.work_dir.join(format!("{PREFIX}{}.ivf", chunk.key));
    let _cleanup = Cleanup(vec![grained.clone()]);

    let layout = stream::Layout::read(chunk.path)?;
    let grain = match measure(chunk, &layout) {
        Ok(grain) => grain,
        Err(e) if crate::job::is_transient(&e) => return Err(e),
        Err(e) => {
            tracing::warn!(
                "[{}] chunk {} gets no film grain, it could not be measured: {e:#}",
                chunk.stem,
                chunk.key
            );
            Vec::new()
        }
    };
    stream::write(chunk.path, &grained, &layout, &grain)
        .with_context(|| format!("write the film grain of chunk {}", chunk.key))?;
    let size = std::fs::metadata(&grained)
        .with_context(|| format!("read the size of {}", grained.display()))?
        .len();
    std::fs::rename(&grained, chunk.path)
        .with_context(|| format!("replace {}", chunk.path.display()))?;
    Ok(size)
}

/// The grain of every frame, in the order they are shown.
fn measure(chunk: &Chunk, layout: &stream::Layout) -> Result<Vec<fit::FrameGrain>> {
    if layout.size_changes {
        bail!("the encoder changes the picture size within it");
    }
    let features = measure::measure(&measure::Inputs {
        source: chunk.reference,
        encode: chunk.path,
        size: measure::Size {
            width: layout.width,
            height: layout.height,
            depth: layout.depth,
        },
        frames: layout.frames,
        threads: chunk.threads,
    })?;
    Ok(fit::fit(
        &features,
        layout.depth,
        chunk.threads,
        chunk.first_frame,
    ))
}

#[cfg(test)]
mod tests;
