use cartwright_core::DriverProfile;

/// How a driver treats its settings, for converting them to other formats and for
/// showing only what applies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Behaviour {
    /// Volumes follow the same curve as in MIDI, rather than scaling evenly.
    pub curved_volume: bool,
    pub reverb: bool,
    /// Songs have a volume of their own.
    pub song_volume: bool,
    /// Vibrations a second for each step of the speed setting.
    pub vibrato_hertz: f64,
    /// Cents of vibrato at the deepest setting.
    pub vibrato_cents: f64,
}

impl Behaviour {
    pub fn of(driver: &DriverProfile) -> Self {
        match driver.id.as_str() {
            "nitro" => Self {
                curved_volume: true,
                reverb: false,
                song_volume: true,
                vibrato_hertz: driver.frame_rate / 512.0,
                vibrato_cents: 98.0,
            },
            "nspc" => Self {
                curved_volume: true,
                reverb: false,
                song_volume: false,
                // Follows the song's ticks. This is for 120 beats a minute.
                vibrato_hertz: f64::from(driver.ticks_per_quarter) * 2.0 / 256.0,
                vibrato_cents: 94.0,
            },
            _ => Self {
                curved_volume: false,
                reverb: true,
                song_volume: false,
                vibrato_hertz: driver.frame_rate / 256.0,
                vibrato_cents: 127.0 / 16.0 * 100.0,
            },
        }
    }
}
