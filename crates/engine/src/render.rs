use std::sync::Arc;

use cartwright_core::{Project, Song};

use crate::{Mode, Sequence, SoundBank, Synth};

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    pub rate: u32,
    pub mode: Mode,
    /// Times to play the looped part before fading.
    pub loops: u32,
    pub fade_seconds: f64,
    /// Safety limit.
    pub max_seconds: f64,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self { rate: 48_000, mode: Mode::Faithful, loops: 2, fade_seconds: 8.0, max_seconds: 1200.0 }
    }
}

/// Time allowed for the last notes and reverb to die away.
const TAIL_SECONDS: f64 = 1.0;

/// Renders a whole song to stereo audio.
pub fn render(
    project: &Project,
    bank: &Arc<SoundBank>,
    song: &Song,
    options: &RenderOptions,
) -> Vec<[f32; 2]> {
    let sequence = Arc::new(Sequence::new(project, song, bank));
    let end = sequence.end_after(options.loops);
    let loops = sequence.has_loop();
    let mut synth = Synth::new(&project.driver, bank.clone(), sequence, options.rate, options.mode);
    let rate = f64::from(options.rate);
    let limit = (options.max_seconds * rate) as usize;
    let mut out: Vec<[f32; 2]> = Vec::new();
    let mut block = [[0.0; 2]; 256];
    while out.len() < limit && synth.tick() < end && !synth.finished() {
        synth.render(&mut block);
        out.extend_from_slice(&block);
    }
    if loops {
        let fade = (options.fade_seconds.max(0.0) * rate) as usize;
        let start = out.len();
        out.resize(start + fade, [0.0; 2]);
        synth.render(&mut out[start..]);
        for (i, sample) in out[start..].iter_mut().enumerate() {
            let gain = 1.0 - i as f32 / fade as f32;
            *sample = sample.map(|s| s * gain);
        }
    } else {
        while out.len() < limit && !synth.finished() {
            synth.render(&mut block);
            out.extend_from_slice(&block);
        }
        let start = out.len();
        out.resize(start + (TAIL_SECONDS * rate) as usize, [0.0; 2]);
        synth.render(&mut out[start..]);
    }
    out
}
