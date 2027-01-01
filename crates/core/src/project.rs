//! The `.cartwright` file: a ZIP of JSON and WAV files.

use std::fs::{self, File};
use std::io::{BufWriter, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::model::{Project, SampleId, Song, SongId};
use crate::wav;

pub const EXTENSION: &str = "cartwright";
const VERSION: u32 = 3;
/// Refuse absurd entries rather than exhausting memory on a damaged file.
const MAX_ENTRY: u64 = 256 << 20;

#[derive(Serialize)]
struct ManifestRef<'a> {
    format: &'a str,
    version: u32,
    song_ids: Vec<SongId>,
    project: &'a Project,
}

#[derive(Deserialize)]
struct Header {
    format: String,
    version: u32,
}

#[derive(Deserialize)]
struct Manifest {
    song_ids: Vec<SongId>,
    project: Project,
}

fn song_path(id: SongId) -> String {
    format!("songs/{:05}.json", id.0)
}

fn sample_path(id: SampleId) -> String {
    format!("samples/{:05}.wav", id.0)
}

impl Project {
    /// Saves to a temporary file first, so a failed save never damages the original.
    pub fn save(&self, path: &Path) -> Result<()> {
        let mut temp = path.as_os_str().to_owned();
        temp.push(format!(".{}.tmp", std::process::id()));
        let temp = PathBuf::from(temp);
        let result = (|| -> Result<()> {
            let mut out = BufWriter::new(File::create(&temp)?);
            self.write_to(&mut out)?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        let result = result.and_then(|()| replace(&temp, path));
        result.with_context(|| format!("could not save {}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Self> {
        File::open(path)
            .map_err(Into::into)
            .and_then(Self::read_from)
            .with_context(|| format!("could not open {}", path.display()))
    }

    pub fn write_to(&self, out: impl Write + Seek) -> Result<()> {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let mut zip = ZipWriter::new(out);
        zip.start_file("project.json", options)?;
        let manifest = ManifestRef {
            format: EXTENSION,
            version: VERSION,
            song_ids: self.songs.keys().copied().collect(),
            project: self,
        };
        serde_json::to_writer_pretty(&mut zip, &manifest)?;
        for (id, song) in &self.songs {
            zip.start_file(song_path(*id), options)?;
            zip.write_all(&serde_json::to_vec(song)?)?;
        }
        for (id, sample) in &self.samples {
            zip.start_file(sample_path(*id), options)?;
            let rate = sample.rate.round().max(1.0) as u32;
            wav::write(&mut zip, 1, rate, sample.root_key, sample.loop_start, &sample.pcm)?;
        }
        zip.finish()?;
        Ok(())
    }

    pub fn read_from(input: impl Read + Seek) -> Result<Self> {
        let mut zip = ZipArchive::new(input).context("not a Cartwright project")?;
        let manifest = read_entry(&mut zip, "project.json").context("not a Cartwright project")?;
        // Check the version before the contents, so newer files give a clear message.
        let header: Header = serde_json::from_slice(&manifest).context("not a Cartwright project")?;
        ensure!(header.format == EXTENSION, "not a Cartwright project");
        ensure!(
            header.version <= VERSION,
            "this project was made by a newer version of Cartwright (format {}, this version reads up to {VERSION})",
            header.version
        );
        let Manifest { song_ids, mut project } =
            serde_json::from_slice(&manifest).context("project.json is damaged")?;
        for id in song_ids {
            let path = song_path(id);
            let song: Song = serde_json::from_slice(&read_entry(&mut zip, &path)?)
                .with_context(|| format!("{path} is damaged"))?;
            project.songs.insert(id, song);
        }
        for (id, sample) in &mut project.samples {
            let path = sample_path(*id);
            let pcm = wav::read_mono(&read_entry(&mut zip, &path)?)
                .with_context(|| format!("{path} is damaged"))?;
            sample.pcm = pcm.into();
        }
        Ok(project)
    }
}

/// Puts a finished temporary file in place of the real one.
fn replace(temp: &Path, path: &Path) -> Result<()> {
    match fs::rename(temp, path) {
        // Windows can redirect a folder to another drive, where renaming fails even
        // within the folder. If copying fails too, the temporary file is kept.
        Err(error) if error.kind() == ErrorKind::CrossesDevices => {
            fs::copy(temp, path)
                .with_context(|| format!("the finished project was left at {}", temp.display()))?;
        }
        result => {
            if result.is_err() {
                let _ = fs::remove_file(temp);
            }
            return result.map_err(Into::into);
        }
    }
    let _ = fs::remove_file(temp);
    Ok(())
}

fn read_entry(zip: &mut ZipArchive<impl Read + Seek>, path: &str) -> Result<Vec<u8>> {
    let entry = zip.by_name(path).with_context(|| format!("{path} is missing"))?;
    let mut bytes = Vec::new();
    entry.take(MAX_ENTRY + 1).read_to_end(&mut bytes).with_context(|| format!("{path} is damaged"))?;
    ensure!(bytes.len() as u64 <= MAX_ENTRY, "{path} is too large");
    Ok(bytes)
}
