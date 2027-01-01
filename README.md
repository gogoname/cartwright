# Cartwright

**Open a video game ROM, pull out its music, and make it your own.**

Cartwright finds the songs and instruments inside a game and puts them in a project
you can play, edit on a piano roll, and save. You can also write new songs with the
game's own instruments. It's written in Rust.

## What it does

- **Extracts** a game's songs, instruments and samples as real notes and settings,
  not as a recording.
- **Plays them like the console did**, by imitating its sound driver and sound
  hardware. A clean mode plays the same music at full quality.
- **Edits** notes, volume, pan, pitch bends, tempo, loops and more, with undo, while
  the song plays.
- **Writes new songs** using any instrument from the game.
- **Exports** to WAV, MIDI and SF2, and imports MIDI.

It can't put edited songs back into a ROM yet.

## Supported games

Games store music in the format of their *sound driver*, so support depends on the
driver as well as the console.

| Console | Sound driver | Tested with |
|---|---|---|
| Game Boy Advance | Nintendo's standard driver (MP2K, also called M4A or Sappy) | Pokémon Emerald, The Minish Cap |
| Nintendo DS | Nintendo's standard format (SDAT) | Mario Kart DS, Pokémon Platinum |
| Super Nintendo | Nintendo's own driver (N-SPC) | A Link to the Past, EarthBound, Super Mario World, Super Metroid |
| Super Nintendo | Square's driver, in its later version | Final Fantasy III (VI in Japan) |
| Super Nintendo | Rare's driver, in its first version | Donkey Kong Country |

Known gaps:

- **DS:** recorded audio streams (STRM) and the reverb a few games add are not
  supported. If the developers left song names in the game, you'll see them.
- **SNES:** sound effects are not supported, and games that changed the driver a lot
  may not be recognised. Other companies often wrote their own drivers. Songs have no
  names, so they are numbered: for Nintendo's driver, 205 is song 5 of the game's
  third set. Echo and a few other SNES effects are lost when you export to SF2 and MIDI.

## Get started

You need [Rust](https://rustup.rs) and your own game ROMs; none are included.
Cartwright has only been tested on Windows so far.

    cargo run --release -p cartwright-app                 Desktop app
    cargo run --release -p cartwright-cli -- help         Command-line tool

In the app, choose **Open…** and pick an unzipped `.gba`, `.nds`, `.sfc` or `.smc`
file, or a saved `.cartwright` project.

## Piano roll

Click a track's name to edit its notes.

| Do this | To |
|---|---|
| Click, or click and drag | Add a note (Draw) or select with a box (Select) |
| Ctrl+click | Add a note to the selection, or take it out |
| Ctrl+drag | Add to the selection with a box, also while drawing |
| Esc | Select nothing |
| Drag a note, or its right edge | Move or resize it |
| Right-click | Delete a note, or a point in the lane below |
| Arrow keys | Move the selection; Shift+Up/Down by an octave |
| Ctrl+C, Ctrl+X | Copy or cut the selected notes |
| Ctrl+V | Paste where the mouse points, or at the playhead if it isn't over the notes |
| Ctrl+D, Ctrl+A | Duplicate the selection, select all |
| D, S, Q | Draw, Select, Quantise |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| Scroll | Move through pitch |
| Shift+scroll, a sideways wheel, or the bar below | Move through time |
| Ctrl+scroll, Alt+scroll | Zoom time or pitch |
| Hold Alt | Ignore snapping |

Unsaved work is copied every 20 seconds and offered back after a crash.

## Import and export

**Export…** saves one song, the starred ones or all music:

- **WAV**, with console or clean sound, and a chosen number of loops and fade.
- **MIDI**, either to use in other software or to bring back into Cartwright.
  The first kind converts volumes and writes out loops that only some tracks have.
- **SF2**, the instruments. Load it in a music program with the MIDI files; their
  instrument numbers match. SF2 can't hold everything a console does, so expect it
  to sound close rather than identical.

**Import…** adds a MIDI file as a new song. Files from elsewhere don't know the
game's instruments, so check each track's instrument afterwards.

The command-line tool does the same with `export` and `import`.

Projects and exported SF2 files contain samples from the game, so keep them to
yourself.

## How the code is organised

| Crate | Purpose |
|---|---|
| `crates/core` | Song and instrument model, `.cartwright` project files |
| `crates/formats` | ROM loading, sound driver detection and extraction |
| `crates/engine` | Playback and rendering |
| `crates/exchange` | MIDI, SF2 and WAV export, MIDI import |
| `crates/app` | The desktop app |
| `crates/cli` | The `cartwright` command |

To support another driver, implement `SoundDriver` in `crates/formats` to read its
music, and `Console` in `crates/engine` to play it.

## Tests

    cargo test

Tests build their own artificial ROMs. To check your own
games too, make a folder named `roms` here and put them in it, unzipped. There are
exact expectations for the games listed above. For SNES games the tests also
run the game's own driver, and compare every note and setting with Cartwright's. Git
ignores that folder.

On Windows, a deeply nested project folder can exceed the linker's path limit
("cannot open file"). Set `CARGO_TARGET_DIR` to a short path if that happens.

## Legal

Cartwright is not affiliated with Nintendo or any game's publisher. Game music and
samples belong to their owners, so only use it with games you own, and don't share
extracted projects or samples.
