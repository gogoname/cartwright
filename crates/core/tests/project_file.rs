use std::collections::BTreeMap;
use std::io::Cursor;

use cartwright_core::*;

fn project() -> Project {
    let zone = |source, envelope| Zone {
        key_low: 0,
        key_high: 127,
        velocity_low: 0,
        velocity_high: 127,
        fixed_key: Some(60),
        root_key: None,
        rate: None,
        pan: Some(-10),
        source,
        envelope,
        hardware_length: 3,
    };
    let sampled = Source::Sample { sample: SampleId(7), fixed_rate: false, reverse: true };
    let psg = Envelope::Psg { attack: 1, decay: 2, sustain: 3, release: 4 };
    let zones = vec![
        zone(sampled, Envelope::Mp2k { attack: 255, decay: 0, sustain: 255, release: 165 }),
        zone(Source::Square { duty: 2, sweep: Some(0) }, psg),
        zone(Source::Wave { steps: [0xAB; 16] }, psg),
        zone(Source::Noise { short: true }, psg),
    ];
    let track = Track {
        name: "Lead".into(),
        notes: vec![Note { start: 4, length: 9, key: 60, velocity: 99, instrument: Some(InstrumentId(3)) }],
        programs: vec![ProgramChange { tick: 0, program: 5, instrument: None }],
        automation: BTreeMap::from([(Param::Pan, vec![Point { tick: 2, value: -64 }])]),
        raw: vec![RawEvent { tick: 1, label: "MEMACC".into(), bytes: vec![1, 2, 3] }],
        loop_range: Some(LoopRange { start: 2, end: 96 }),
        end: 96,
    };
    let song = Song {
        name: "Título ♪".into(),
        category: Category::Music,
        favourite: true,
        ticks_per_quarter: 24,
        tempo: vec![TempoPoint { tick: 0, bpm: 120.0 }, TempoPoint { tick: 48, bpm: 60.0 }],
        tracks: vec![track],
        bank: Some(BankId(0)),
        reverb: Some(50),
        volume: 90,
        priority: 1,
        origin: Some(SongOrigin { index: 1, address: 0x1234, player: 0 }),
    };
    Project {
        name: "Test".into(),
        source: None,
        driver: DriverProfile {
            id: "x".into(),
            name: "X".into(),
            ticks_per_quarter: 24,
            max_tracks: 16,
            max_sample_voices: 5,
            max_pulse_voices: 0,
            max_noise_voices: 1,
            mix_rate: 13379,
            frame_rate: 59.7275,
            master_volume: 0.8125,
            default_reverb: 0,
            snes: None,
            params: vec![ParamSpec { param: Param::Volume, min: 0, max: 127, default: 0 }],
        },
        songs: BTreeMap::from([(SongId(12), song)]),
        instruments: BTreeMap::from([(
            InstrumentId(3),
            Instrument { name: "Kit".into(), zones, origin: None },
        )]),
        banks: BTreeMap::from([(
            BankId(0),
            Bank { name: "B".into(), programs: BTreeMap::from([(5, InstrumentId(3))]), address: None },
        )]),
        samples: BTreeMap::from([(
            SampleId(7),
            Sample {
                name: "S".into(),
                rate: 13379.123,
                root_key: 60,
                loop_start: Some(1),
                address: None,
                pcm: vec![i16::MIN, 0, 256, i16::MAX].into(),
            },
        )]),
        warnings: vec!["careful".into()],
    }
}

fn bytes(project: &Project) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    project.write_to(&mut out).unwrap();
    out.into_inner()
}

#[test]
fn everything_survives_a_round_trip() {
    let original = project();
    assert_eq!(Project::read_from(Cursor::new(bytes(&original))).unwrap(), original);
}

#[test]
fn saving_replaces_the_old_file_and_leaves_no_temporary() {
    let folder = std::env::temp_dir().join(format!("cartwright-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("a.cartwright");
    let mut project = project();
    project.save(&path).unwrap();
    project.name = "Second".into();
    project.save(&path).unwrap();
    assert_eq!(Project::load(&path).unwrap(), project);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn damaged_files_are_errors_not_panics() {
    let good = bytes(&project());
    assert!(Project::read_from(Cursor::new(b"nonsense".to_vec())).is_err());
    for cut in (0..good.len()).step_by(17) {
        assert!(Project::read_from(Cursor::new(good[..cut].to_vec())).is_err());
    }
    // Any single damaged byte may or may not be noticed, but must never panic.
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 0xFF;
        let _ = Project::read_from(Cursor::new(bad));
    }
}

#[test]
fn time_follows_tempo_changes() {
    let song = &project().songs[&SongId(12)];
    assert_eq!(song.seconds_at(24), 0.5);
    assert_eq!(song.seconds_at(96), 1.0 + 2.0);
}

#[test]
fn playback_position_follows_the_loop() {
    let track = &project().songs[&SongId(12)].tracks[0]; // loops from 2 to 96
    assert_eq!([0, 95, 96, 97, 190].map(|tick| track.position(tick)), [0, 95, 2, 3, 2]);
}
