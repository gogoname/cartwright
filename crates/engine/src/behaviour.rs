use cartwright_core::{DriverProfile, Param};

/// How a driver treats its settings, for converting them to other formats and for
/// showing only what applies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Behaviour {
    /// Volumes follow the same curve as in MIDI, rather than scaling evenly.
    pub curved_volume: bool,
    pub reverb: bool,
    /// Songs have a volume of their own.
    pub song_volume: bool,
    /// Vibrations a second at the speed that songs start with.
    pub vibrato_hertz: f64,
    /// Cents of vibrato at the deepest setting.
    pub vibrato_cents: f64,
}

impl Behaviour {
    pub fn of(driver: &DriverProfile) -> Self {
        let speed = f64::from(driver.param(Param::LfoSpeed).map_or(22, |s| s.default));
        let pause = f64::from(driver.param(Param::LfoPause).map_or(1, |s| s.default.max(1)));
        match driver.id.as_str() {
            "nitro" => Self {
                curved_volume: true,
                reverb: false,
                song_volume: true,
                vibrato_hertz: speed * driver.frame_rate / 512.0,
                vibrato_cents: 98.0,
            },
            "nspc" => Self {
                curved_volume: true,
                reverb: false,
                song_volume: false,
                // Follows the song's ticks. This is for 120 beats a minute.
                vibrato_hertz: speed * f64::from(driver.ticks_per_quarter) * 2.0 / 256.0,
                vibrato_cents: 94.0,
            },
            "square" => Self {
                curved_volume: false,
                reverb: false,
                song_volume: false,
                // The setting is how many updates it takes to get to the far side.
                vibrato_hertz: driver.frame_rate / (speed.max(1.0) * 2.0),
                vibrato_cents: 50.0,
            },
            "rare" => Self {
                curved_volume: false,
                reverb: false,
                song_volume: false,
                // The setting is how many steps it takes to get to the far side.
                vibrato_hertz: driver.frame_rate / (speed.max(1.0) * 2.0 * pause),
                // Each step is a fixed part of the chip's pitch, so this is for the key
                // that plays samples at their own rate.
                vibrato_cents: 1200.0 * (1.0 + 127.0 * speed / 2.0 / 4096.0).log2(),
            },
            _ => Self {
                curved_volume: false,
                reverb: true,
                song_volume: false,
                vibrato_hertz: speed * driver.frame_rate / 256.0,
                vibrato_cents: 127.0 / 16.0 * 100.0,
            },
        }
    }
}
