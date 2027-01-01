//! Live playback. The interface builds and destroys players; the audio thread only
//! swaps them, so it never allocates, frees or waits.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use anyhow::{Context, Result, bail};
use cartwright_core::{DriverProfile, InstrumentId, Project, Song};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::{Mode, Sequence, SoundBank, Synth};

pub const METERS: usize = 32;
const QUEUE: usize = 256;
/// Time to fade when stopping or switching songs, which avoids clicks.
const FADE_SECONDS: f32 = 0.005;

enum Command {
    Song(Box<Synth>),
    /// An edited version of the current song.
    Update(Arc<Sequence>),
    Preview(Box<Synth>),
    Play(bool),
    Muted(u32),
    Volume(f32),
    NoteOn {
        instrument: u32,
        key: u8,
        velocity: u8,
    },
    NoteOff {
        key: u8,
    },
}

/// Things the audio thread is done with, sent back to be freed.
enum Discarded {
    Synth(#[allow(dead_code)] Box<Synth>),
    Sequence(#[allow(dead_code)] Arc<Sequence>),
}

/// What the audio thread reports back.
#[derive(Default)]
struct Status {
    tick: AtomicU64,
    playing: AtomicBool,
    failed: AtomicBool,
    levels: [AtomicU32; METERS],
}

struct Mixer {
    commands: Consumer<Command>,
    discarded: Producer<Discarded>,
    status: Arc<Status>,
    song: Option<Box<Synth>>,
    next_song: Option<Box<Synth>>,
    preview: Option<Box<Synth>>,
    playing: bool,
    muted: u32,
    volume: f32,
    /// Current fade position of the song.
    fade: f32,
    fade_step: f32,
    scratch: [[f32; 2]; 128],
}

impl Mixer {
    fn process(&mut self, out: &mut [[f32; 2]]) {
        for block in out.chunks_mut(self.scratch.len()) {
            self.take_commands();
            self.mix(block);
        }
        self.report();
    }

    fn take_commands(&mut self) {
        // Every swap may discard two players, so only go on while they'd fit.
        while self.discarded.slots() >= 3 {
            let Ok(command) = self.commands.pop() else { return };
            match command {
                Command::Song(synth) => {
                    let replaced = self.next_song.replace(synth);
                    self.discard(replaced);
                }
                Command::Update(sequence) => {
                    let old = match self.next_song.as_mut().or(self.song.as_mut()) {
                        Some(song) => song.replace_sequence(sequence),
                        None => sequence,
                    };
                    self.discard_any(Discarded::Sequence(old));
                }
                Command::Preview(synth) => {
                    let replaced = self.preview.replace(synth);
                    self.discard(replaced);
                }
                Command::Play(playing) => self.playing = playing,
                Command::Muted(muted) => {
                    self.muted = muted;
                    if let Some(song) = &mut self.song {
                        song.set_muted(muted);
                    }
                }
                Command::Volume(volume) => self.volume = volume,
                Command::NoteOn { instrument, key, velocity } => {
                    if let Some(preview) = &mut self.preview {
                        preview.note_on(instrument, key, velocity);
                    }
                }
                Command::NoteOff { key } => {
                    if let Some(preview) = &mut self.preview {
                        preview.note_off(key);
                    }
                }
            }
        }
    }

    fn discard(&mut self, synth: Option<Box<Synth>>) {
        if let Some(synth) = synth {
            self.discard_any(Discarded::Synth(synth));
        }
    }

    fn discard_any(&mut self, item: Discarded) {
        if let Err(rtrb::PushError::Full(item)) = self.discarded.push(item) {
            // Unreachable while `take_commands` checks for space. Leaking is still
            // better than freeing memory here.
            std::mem::forget(item);
        }
    }

    fn mix(&mut self, out: &mut [[f32; 2]]) {
        if self.next_song.is_some() && (self.fade <= 0.0 || self.song.is_none()) {
            let mut next = self.next_song.take();
            if let Some(next) = &mut next {
                next.set_muted(self.muted);
            }
            let previous = std::mem::replace(&mut self.song, next);
            self.discard(previous);
            self.fade = 0.0;
        }
        out.fill([0.0; 2]);
        let scratch = &mut self.scratch[..out.len()];
        let target = if self.playing && self.next_song.is_none() { 1.0 } else { 0.0 };
        if let Some(song) = &mut self.song
            && (target > 0.0 || self.fade > 0.0)
        {
            song.render(scratch);
            for (out, sample) in out.iter_mut().zip(scratch.iter()) {
                self.fade = if target > self.fade {
                    (self.fade + self.fade_step).min(1.0)
                } else {
                    (self.fade - self.fade_step).max(target)
                };
                *out = sample.map(|s| s * self.fade);
            }
            if song.finished() {
                self.playing = false;
            }
        }
        if let Some(preview) = &mut self.preview {
            preview.render(scratch);
            for (out, sample) in out.iter_mut().zip(scratch.iter()) {
                out[0] += sample[0];
                out[1] += sample[1];
            }
        }
        for sample in out {
            *sample = sample.map(|s| (s * self.volume).clamp(-1.0, 1.0));
        }
    }

    fn report(&self) {
        let mut levels = [0.0; METERS];
        // While a seek is waiting its turn, report where it will land.
        if let Some(song) = self.next_song.as_ref().or(self.song.as_ref()) {
            self.status.tick.store(song.tick(), Relaxed);
            if self.playing {
                song.levels(&mut levels);
            }
        }
        self.status.playing.store(self.playing, Relaxed);
        for (slot, level) in self.status.levels.iter().zip(levels) {
            slot.store(level.to_bits(), Relaxed);
        }
    }
}

/// The interface's handle to the sound device.
pub struct Player {
    // Dropping this stops the audio thread.
    _stream: cpal::Stream,
    controls: Controls,
}

struct Controls {
    commands: Producer<Command>,
    discarded: Consumer<Discarded>,
    /// The song version last sent, to tell whether an edit can be swapped in.
    current: Option<Arc<Sequence>>,
    status: Arc<Status>,
    rate: u32,
    muted: u32,
}

fn channel(rate: u32) -> (Mixer, Controls) {
    let (commands, receiver) = RingBuffer::new(QUEUE);
    let (sender, discarded) = RingBuffer::new(QUEUE);
    let status = Arc::new(Status::default());
    let mixer = Mixer {
        commands: receiver,
        discarded: sender,
        status: status.clone(),
        song: None,
        next_song: None,
        preview: None,
        playing: false,
        muted: 0,
        volume: 1.0,
        fade: 0.0,
        fade_step: 1.0 / (FADE_SECONDS * rate as f32),
        scratch: [[0.0; 2]; 128],
    };
    (mixer, Controls { commands, discarded, current: None, status, rate, muted: 0 })
}

impl Player {
    pub fn open() -> Result<Self> {
        let device = cpal::default_host().default_output_device().context("no sound device found")?;
        let config = device.default_output_config().context("the sound device can't be used")?;
        let (mixer, controls) = channel(config.sample_rate());
        let status = controls.status.clone();
        let stream = match config.sample_format() {
            SampleFormat::F32 => start::<f32>(&device, config.into(), mixer, status),
            SampleFormat::I16 => start::<i16>(&device, config.into(), mixer, status),
            SampleFormat::I32 => start::<i32>(&device, config.into(), mixer, status),
            SampleFormat::U16 => start::<u16>(&device, config.into(), mixer, status),
            other => bail!("the sound device uses an unsupported format ({other})"),
        }
        .context("could not start the sound device")?;
        Ok(Self { _stream: stream, controls })
    }

    /// True if the device stopped working, e.g. was unplugged. Open a new player.
    pub fn failed(&self) -> bool {
        self.controls.status.failed.load(Relaxed)
    }

    /// Frees players the audio thread is done with. Call regularly.
    pub fn collect(&mut self) {
        while self.controls.discarded.pop().is_ok() {}
    }

    /// Switches to a song, starting from `tick`. Keeps playing or stays paused.
    pub fn load(&mut self, project: &Project, bank: &Arc<SoundBank>, song: &Song, mode: Mode, tick: u64) {
        let sequence = Arc::new(Sequence::new(project, song, bank));
        self.controls.current = Some(sequence.clone());
        let mut synth = Synth::new(&project.driver, bank.clone(), sequence, self.controls.rate, mode);
        // Muted tracks shouldn't leave echoes of what they did before.
        synth.set_muted(self.controls.muted);
        synth.skip_to(tick);
        self.controls.send(Command::Song(Box::new(synth)));
    }

    /// Takes up edits to the loaded song without a break in the sound. Returns false
    /// if the song's length, loops or number of tracks changed, which needs a `load`.
    #[must_use]
    pub fn update(&mut self, project: &Project, bank: &Arc<SoundBank>, song: &Song) -> bool {
        let sequence = Arc::new(Sequence::new(project, song, bank));
        let fits = self.controls.current.as_ref().is_some_and(|old| Synth::same_shape(old, &sequence));
        if fits {
            self.controls.current = Some(sequence.clone());
            self.controls.send(Command::Update(sequence));
        }
        fits
    }

    /// Prepares to play a project's instruments by hand.
    pub fn load_preview(&mut self, driver: &DriverProfile, bank: &Arc<SoundBank>, mode: Mode) {
        let synth = preview(driver, bank, self.controls.rate, mode);
        self.controls.send(Command::Preview(Box::new(synth)));
    }

    pub fn play(&mut self, playing: bool) {
        self.controls.send(Command::Play(playing));
    }

    /// One bit per track.
    pub fn set_muted(&mut self, tracks: u32) {
        self.controls.muted = tracks;
        self.controls.send(Command::Muted(tracks));
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.controls.send(Command::Volume(volume));
    }

    pub fn note_on(&mut self, bank: &SoundBank, instrument: InstrumentId, key: u8, velocity: u8) {
        if let Some(instrument) = bank.index(instrument) {
            self.controls.send(Command::NoteOn { instrument, key, velocity });
        }
    }

    pub fn note_off(&mut self, key: u8) {
        self.controls.send(Command::NoteOff { key });
    }

    pub fn is_playing(&self) -> bool {
        self.controls.status.playing.load(Relaxed)
    }

    /// Ticks played, counting loops.
    pub fn tick(&self) -> u64 {
        self.controls.status.tick.load(Relaxed)
    }

    pub fn level(&self, track: usize) -> f32 {
        self.controls.status.levels.get(track).map_or(0.0, |l| f32::from_bits(l.load(Relaxed)))
    }
}

impl Controls {
    fn send(&mut self, command: Command) {
        // Only fills up if the device has stopped, which `failed` reports.
        let _ = self.commands.push(command);
    }
}

fn preview(driver: &DriverProfile, bank: &Arc<SoundBank>, rate: u32, mode: Mode) -> Synth {
    let mut synth = Synth::new(driver, bank.clone(), Arc::new(Sequence::for_preview(driver)), rate, mode);
    synth.skip_to(1);
    synth
}

fn start<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut mixer: Mixer,
    status: Arc<Status>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels).max(1);
    let mut buffer = [[0.0f32; 2]; 256];
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            for block in data.chunks_mut(buffer.len() * channels) {
                let frames = block.len() / channels;
                mixer.process(&mut buffer[..frames]);
                for (frame, [left, right]) in block.chunks_mut(channels).zip(&buffer) {
                    match frame {
                        [only] => *only = T::from_sample((left + right) / 2.0),
                        [a, b, rest @ ..] => {
                            *a = T::from_sample(*left);
                            *b = T::from_sample(*right);
                            rest.fill(T::from_sample(0.0));
                        }
                        [] => {}
                    }
                }
            }
        },
        move |error: cpal::Error| {
            // Brief glitches recover by themselves.
            if !matches!(error.kind(), ErrorKind::DeviceChanged | ErrorKind::Xrun | ErrorKind::RealtimeDenied)
            {
                status.failed.store(true, Relaxed);
            }
        },
        None,
    )?;
    stream.play()?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cartwright_formats::testrom::{TestRom, voice};
    use cartwright_formats::{RomImage, detect};

    fn project() -> Project {
        let mut rom = TestRom::default();
        let sample = rom.sample(8000, Some(0), &[100; 64]);
        let square = voice(1, 60, 0, 0, 2, [0, 0, 15, 0]);
        let voices = rom.add(&[voice(0, 60, 0, 0, sample, [255, 0, 255, 0]), square].concat());
        let track = rom.add(&[0xBD, 1, 0xBE, 127, 0xFF, 60, 127, 0xB0, 0xFF, 64, 0xB0, 0xB1]);
        rom.song(voices, 0, &[track, track]);
        rom.song(voices, 0, &[track]);
        let rom = RomImage::from_bytes(rom.finish()).unwrap();
        let (driver, candidate) = detect(&rom).unwrap();
        driver.extract(&rom, &candidate, &mut |_| {}).unwrap()
    }

    fn peak(mixer: &mut Mixer, seconds: f32) -> f32 {
        let mut out = vec![[0.0; 2]; (seconds * 48_000.0) as usize];
        mixer.process(&mut out);
        out.iter().flatten().fold(0.0, |peak, s| peak.max(s.abs()))
    }

    fn song(project: &Project, bank: &Arc<SoundBank>, tick: u64) -> Command {
        let sequence = Arc::new(Sequence::new(project, project.songs.values().next().unwrap(), bank));
        let mut synth = Synth::new(&project.driver, bank.clone(), sequence, 48_000, Mode::Faithful);
        synth.skip_to(tick);
        Command::Song(Box::new(synth))
    }

    #[test]
    fn plays_pauses_mutes_and_ends() {
        let project = project();
        let bank = Arc::new(SoundBank::new(&project));
        let (mut mixer, mut controls) = channel(48_000);
        controls.send(song(&project, &bank, 0));
        assert_eq!(peak(&mut mixer, 0.1), 0.0, "silent until told to play");
        controls.send(Command::Play(true));
        assert!(peak(&mut mixer, 0.1) > 0.1);
        assert!(controls.status.playing.load(Relaxed));
        assert!(f32::from_bits(controls.status.levels[0].load(Relaxed)) > 0.0);

        controls.send(Command::Muted(0b11));
        peak(&mut mixer, 0.5); // Let the output filter settle.
        assert!(peak(&mut mixer, 0.1) < 0.01);
        controls.send(Command::Muted(0));
        assert!(peak(&mut mixer, 0.1) > 0.1);

        controls.send(Command::Play(false));
        peak(&mut mixer, 0.02);
        let tick = controls.status.tick.load(Relaxed);
        assert_eq!(peak(&mut mixer, 0.5), 0.0);
        assert_eq!(controls.status.tick.load(Relaxed), tick, "paused songs stay put");

        controls.send(Command::Play(true));
        peak(&mut mixer, 5.0);
        assert!(!controls.status.playing.load(Relaxed), "stops at the end");
    }

    #[test]
    fn replaced_players_come_back_to_be_freed() {
        let project = project();
        let bank = Arc::new(SoundBank::new(&project));
        let (mut mixer, mut controls) = channel(48_000);
        controls.send(Command::Play(true));
        for tick in [0, 50, 100] {
            controls.send(song(&project, &bank, tick));
            peak(&mut mixer, 0.05);
        }
        assert_eq!(controls.discarded.slots(), 2);
        assert!((100..110).contains(&controls.status.tick.load(Relaxed)));
    }

    #[test]
    fn edits_are_heard_while_playing() {
        let mut project = project();
        let bank = Arc::new(SoundBank::new(&project));
        let (mut mixer, mut controls) = channel(48_000);
        controls.send(song(&project, &bank, 0));
        controls.send(Command::Play(true));
        assert!(peak(&mut mixer, 0.05) > 0.1);
        let tick = controls.status.tick.load(Relaxed);
        // Silence everything from here on.
        for track in &mut project.songs.values_mut().next().unwrap().tracks {
            track.notes.clear();
            track
                .automation
                .insert(cartwright_core::Param::Volume, vec![cartwright_core::Point { tick: 0, value: 0 }]);
        }
        let edited = Sequence::new(&project, project.songs.values().next().unwrap(), &bank);
        controls.send(Command::Update(Arc::new(edited)));
        peak(&mut mixer, 0.5);
        assert!(peak(&mut mixer, 0.05) < 0.01);
        assert!(controls.status.tick.load(Relaxed) > tick, "carries on from the same place");
        assert_eq!(controls.discarded.slots(), 1);
    }

    #[test]
    fn instruments_play_by_hand() {
        let project = project();
        let bank = Arc::new(SoundBank::new(&project));
        let (mut mixer, mut controls) = channel(48_000);
        controls.send(Command::Preview(Box::new(preview(&project.driver, &bank, 48_000, Mode::Faithful))));
        assert!(peak(&mut mixer, 0.1) < 1e-3);
        for instrument in 0..2 {
            controls.send(Command::NoteOn { instrument, key: 60, velocity: 100 });
            assert!(peak(&mut mixer, 0.1) > 0.1, "instrument {instrument}");
            controls.send(Command::NoteOff { key: 60 });
            peak(&mut mixer, 1.0);
            assert!(peak(&mut mixer, 0.1) < 0.01, "instrument {instrument} kept ringing");
        }
    }
}
