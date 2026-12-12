//! Test support. NOT part of the application: it is only a dev-dependency of the crates whose
//! tests need real files on disk.
//!
//! Why hand-built files: they are deterministic, need no external tools (gst-launch, lame)
//! and never need lofty's write APIs (rule 3). A tagged FLAC without audio frames is enough for
//! everything that reads tags, art and lyrics. Tests that need decodable audio use [`wav_bytes`].
//!
//! The fixture library ([`build_library`]) mirrors the situations the grouping and scanning
//! rules exist for (multi-disc folders, compilations, MusicBrainz editions, untagged files …).
#![allow(clippy::disallowed_methods)] // this crate only ever writes into test temp dirs

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// A solid-colour PNG (embedded cover art, cover files).
pub fn solid_png(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(width, height, image::Rgb(rgb));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).expect("encode png");
    out.into_inner()
}

/// A PNG of noise (it does not compress): for large-picture tests.
pub fn noise_png(width: u32, height: u32) -> Vec<u8> {
    let mut x: u32 = 0x9E37_79B9;
    let img = image::RgbImage::from_fn(width, height, |_, _| {
        let mut px = [0u8; 3];
        for c in &mut px {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *c = x as u8;
        }
        image::Rgb(px)
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).expect("encode png");
    out.into_inner()
}

/// A solid-colour JPEG.
pub fn solid_jpeg(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(width, height, image::Rgb(rgb));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Jpeg).expect("encode jpeg");
    out.into_inner()
}

/// 16-bit mono PCM WAV with a sine tone, decodable by GStreamer.
pub fn wav_bytes(secs: f32, rate: u32) -> Vec<u8> {
    let frames = (secs * rate as f32) as u32;
    let data: Vec<u8> = (0..frames)
        .flat_map(|i| (((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16).to_le_bytes())
        .collect();
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 0x0001_0001, rate, rate * 2, 0x0010_0002] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}

/// A FLAC file with Vorbis comments and an optional embedded picture, and no audio frames.
/// The claimed length comes from STREAMINFO.
#[derive(Debug, Clone)]
pub struct TinyFlac {
    comments: Vec<(String, String)>,
    picture: Option<Vec<u8>>,
    extra_pictures: Vec<(u32, String, String, Vec<u8>)>,
    raw_blocks: Vec<(u8, Vec<u8>)>,
    seconds: u32,
    sample_rate: u32,
}

impl Default for TinyFlac {
    fn default() -> Self {
        TinyFlac {
            comments: vec![],
            picture: None,
            extra_pictures: vec![],
            raw_blocks: vec![],
            seconds: 180,
            sample_rate: 44100,
        }
    }
}

impl TinyFlac {
    pub fn new() -> Self {
        Self::default()
    }
    /// Add one Vorbis comment (repeat the key for multi-value fields).
    pub fn tag(mut self, key: &str, value: &str) -> Self {
        self.comments.push((key.into(), value.into()));
        self
    }
    pub fn tags(mut self, tags: &[(&str, &str)]) -> Self {
        for (k, v) in tags {
            self.comments.push(((*k).into(), (*v).into()));
        }
        self
    }
    /// Add another PICTURE block (type, mime, description, bytes), after the `art` one.
    pub fn picture(mut self, pic_type: u32, mime: &str, description: &str, data: Vec<u8>) -> Self {
        self.extra_pictures
            .push((pic_type, mime.into(), description.into(), data));
        self
    }
    /// Add a raw metadata block (e.g. 2 = APPLICATION, 3 = SEEKTABLE, 5 = CUESHEET), to check that
    /// blocks the editor does not know survive a write.
    pub fn raw_block(mut self, kind: u8, body: Vec<u8>) -> Self {
        self.raw_blocks.push((kind, body));
        self
    }
    /// Embed `png` as the front cover.
    pub fn art(mut self, png: Vec<u8>) -> Self {
        self.picture = Some(png);
        self
    }
    pub fn seconds(mut self, s: u32) -> Self {
        self.seconds = s;
        self
    }

    pub fn build(&self) -> Vec<u8> {
        let mut out = b"fLaC".to_vec();
        let block = |out: &mut Vec<u8>, kind: u8, last: bool, body: &[u8]| {
            out.push(kind | if last { 0x80 } else { 0 });
            out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
            out.extend_from_slice(body);
        };
        // STREAMINFO
        let mut si = vec![0x10, 0x00, 0x10, 0x00]; // block sizes
        si.extend([0; 6]); // frame sizes unknown
        let total = self.seconds as u64 * self.sample_rate as u64;
        let packed: u64 = ((self.sample_rate as u64) << 44) | (1 << 41) | (15 << 36) | (total & 0xF_FFFF_FFFF);
        si.extend(packed.to_be_bytes());
        si.extend([0; 16]);
        block(&mut out, 0, false, &si);
        // VORBIS_COMMENT
        let mut vc = Vec::new();
        vc.extend(4u32.to_le_bytes());
        vc.extend(b"test");
        vc.extend((self.comments.len() as u32).to_le_bytes());
        for (k, v) in &self.comments {
            let line = format!("{k}={v}");
            vc.extend((line.len() as u32).to_le_bytes());
            vc.extend(line.as_bytes());
        }
        // Remaining blocks: raw blocks, the `art` picture, extra pictures. The last one gets the
        // last-block flag.
        let mut rest: Vec<(u8, Vec<u8>)> = self.raw_blocks.clone();
        let pic_block = |t: u32, mime: &str, desc: &str, data: &[u8]| {
            let mut p = Vec::new();
            p.extend(t.to_be_bytes());
            for s in [mime, desc] {
                p.extend((s.len() as u32).to_be_bytes());
                p.extend(s.as_bytes());
            }
            for v in [1u32, 1, 24, 0] {
                p.extend(v.to_be_bytes()); // width, height, depth, colours (informational)
            }
            p.extend((data.len() as u32).to_be_bytes());
            p.extend(data);
            p
        };
        if let Some(png) = &self.picture {
            rest.push((6, pic_block(3, "image/png", "", png)));
        }
        for (t, mime, desc, data) in &self.extra_pictures {
            rest.push((6, pic_block(*t, mime, desc, data)));
        }
        block(&mut out, 4, rest.is_empty(), &vc);
        let n = rest.len();
        for (i, (kind, body)) in rest.into_iter().enumerate() {
            block(&mut out, kind, i + 1 == n, &body);
        }
        out
    }

    pub fn write(&self, path: &Path) {
        write_file(path, &self.build());
    }
}

/// An MP3 with an ID3v2.4 (or v2.3) tag and a few silent MPEG frames.
#[derive(Debug, Clone, Default)]
pub struct TinyMp3 {
    text: Vec<(String, String)>,
    user_text: Vec<(String, String)>,
    v23: bool,
    raw_frames: Vec<(String, Vec<u8>)>,
    pictures: Vec<(u8, String, String, Vec<u8>)>,
    id3v1_title: Option<String>,
    frames: usize,
}

impl TinyMp3 {
    pub fn new() -> Self {
        Self::default()
    }
    /// A text frame: `TIT2`, `TPE1`, `TALB`, `TPE2`, `TRCK`, `TPOS` …
    pub fn frame(mut self, id: &str, text: &str) -> Self {
        self.text.push((id.into(), text.into()));
        self
    }
    /// A `TXXX` user text frame.
    pub fn txxx(mut self, description: &str, value: &str) -> Self {
        self.user_text.push((description.into(), value.into()));
        self
    }
    /// Write an ID3v2.3 tag instead of v2.4 (text frames in Latin-1).
    pub fn v23(mut self) -> Self {
        self.v23 = true;
        self
    }
    /// A frame with any id and a raw body (e.g. an unknown `XYZW` frame or a `PRIV` frame).
    pub fn raw_frame(mut self, id: &str, body: Vec<u8>) -> Self {
        self.raw_frames.push((id.into(), body));
        self
    }
    /// An `APIC` frame.
    pub fn apic(mut self, pic_type: u8, mime: &str, description: &str, data: Vec<u8>) -> Self {
        self.pictures.push((pic_type, mime.into(), description.into(), data));
        self
    }
    /// Also append an ID3v1 tag with this title.
    pub fn id3v1(mut self, title: &str) -> Self {
        self.id3v1_title = Some(title.into());
        self
    }
    /// Number of 417-byte MPEG frames (default 8). Each frame gets a different payload byte, so a
    /// change in the audio is detectable.
    pub fn mpeg_frames(mut self, n: usize) -> Self {
        self.frames = n;
        self
    }

    pub fn build(&self) -> Vec<u8> {
        fn syncsafe(n: usize) -> [u8; 4] {
            [
                (n >> 21) as u8 & 0x7F,
                (n >> 14) as u8 & 0x7F,
                (n >> 7) as u8 & 0x7F,
                n as u8 & 0x7F,
            ]
        }
        let v23 = self.v23;
        let size = |n: usize| if v23 { (n as u32).to_be_bytes() } else { syncsafe(n) };
        let frame = |id: &str, body: &[u8]| -> Vec<u8> {
            let mut f = id.as_bytes().to_vec();
            f.extend(size(body.len()));
            f.extend([0, 0]);
            f.extend(body);
            f
        };
        // v2.4: UTF-8 (3). v2.3 has no UTF-8: Latin-1 (0).
        let enc = if v23 { 0u8 } else { 3u8 };
        let mut frames = Vec::new();
        for (id, text) in &self.text {
            let mut b = vec![enc];
            b.extend(text.as_bytes());
            frames.extend(frame(id, &b));
        }
        for (desc, value) in &self.user_text {
            let mut b = vec![enc];
            b.extend(desc.as_bytes());
            b.push(0);
            b.extend(value.as_bytes());
            frames.extend(frame("TXXX", &b));
        }
        for (t, mime, desc, data) in &self.pictures {
            let mut b = vec![enc];
            b.extend(mime.as_bytes());
            b.push(0);
            b.push(*t);
            b.extend(desc.as_bytes());
            b.push(0);
            b.extend(data);
            frames.extend(frame("APIC", &b));
        }
        for (id, body) in &self.raw_frames {
            frames.extend(frame(id, body));
        }
        let mut out = if v23 {
            b"ID3\x03\x00\x00".to_vec()
        } else {
            b"ID3\x04\x00\x00".to_vec()
        };
        out.extend(syncsafe(frames.len()));
        out.extend(frames);
        // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, no padding: 417-byte frames.
        let n = if self.frames == 0 { 8 } else { self.frames };
        for i in 0..n {
            let mut f = vec![(i % 251) as u8; 417];
            f[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
            out.extend(f);
        }
        if let Some(title) = &self.id3v1_title {
            let mut t = b"TAG".to_vec();
            let mut field = title.as_bytes().to_vec();
            field.resize(30, 0);
            t.extend(field);
            t.resize(127, 0);
            t.push(255); // genre: none
            out.extend(t);
        }
        out
    }

    pub fn write(&self, path: &Path) {
        write_file(path, &self.build());
    }
}

pub fn write_file(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("file has a parent")).expect("create dirs");
    std::fs::write(path, bytes).expect("write fixture");
}

/// One album's worth of FLACs: `(file name, extra tags)` share `common` tags.
fn album(root: &Path, dir: &str, common: &[(&str, &str)], tracks: &[(&str, &[(&str, &str)])]) {
    for (file, extra) in tracks {
        TinyFlac::new()
            .tags(common)
            .tags(extra)
            .write(&root.join(dir).join(file));
    }
}

/// Where the interesting files of [`build_library`] are.
#[derive(Debug, Clone)]
pub struct FixtureLibrary {
    pub root: PathBuf,
    /// 3-track album with art embedded in track 1 and a `cover.jpg` file.
    pub album_one: PathBuf,
    pub playlists_dir: PathBuf,
}

/// Build a small library exercising the grouping/scanning rules:
///
/// * `Artist A/Album One`: 3 tracks, multi-value ARTIST on track 2 (feat.), embedded art on track
///   1, `cover.jpg`, ReplayGain tags, embedded lyrics on track 3.
/// * `Artist A/Album Two/CD1` + `CD2`: disc folders, DISCNUMBER tags: ONE album.
/// * `Various/Mixtape`: no ALBUMARTIST, no COMPILATION flag, different artists: a compilation.
/// * `Artist B/Deluxe` and `Artist B/Standard`: same album title, different MusicBrainz release
///   ids: TWO albums.
/// * `Misc/untagged.flac` and `Misc/song.mp3` (ID3v2 with a custom TXXX frame).
/// * `Playlists/Road.m3u8`: an external playlist.
pub fn build_library(root: &Path) -> FixtureLibrary {
    let a1 = [
        ("ARTIST", "Artist A"),
        ("ALBUMARTIST", "Artist A"),
        ("ALBUM", "Album One"),
        ("DATE", "2001"),
    ];
    TinyFlac::new()
        .tags(&a1)
        .tags(&[
            ("TITLE", "One"),
            ("TRACKNUMBER", "1"),
            ("REPLAYGAIN_TRACK_GAIN", "-6.50 dB"),
            ("REPLAYGAIN_ALBUM_GAIN", "-7.00 dB"),
        ])
        .art(solid_png(300, 300, [200, 30, 30]))
        .write(&root.join("Artist A/Album One/01.flac"));
    TinyFlac::new()
        .tags(&a1)
        .tags(&[
            ("TITLE", "Two"),
            ("TRACKNUMBER", "2"),
            ("ARTIST", "Guest"),
            ("ARTISTS", "Artist A"),
            ("ARTISTS", "Guest"),
        ])
        .write(&root.join("Artist A/Album One/02.flac"));
    TinyFlac::new()
        .tags(&a1)
        .tags(&[
            ("TITLE", "Three"),
            ("TRACKNUMBER", "3"),
            ("LYRICS", "[00:01.00]embedded line"),
        ])
        .write(&root.join("Artist A/Album One/03.flac"));
    write_file(
        &root.join("Artist A/Album One/cover.jpg"),
        &solid_jpeg(300, 300, [10, 120, 200]),
    );

    let a2 = [
        ("ARTIST", "Artist A"),
        ("ALBUMARTIST", "Artist A"),
        ("ALBUM", "Album Two"),
        ("DATE", "2005"),
    ];
    album(
        root,
        "Artist A/Album Two/CD1",
        &a2,
        &[(
            "01.flac",
            &[("TITLE", "D1T1"), ("TRACKNUMBER", "1"), ("DISCNUMBER", "1")],
        )],
    );
    album(
        root,
        "Artist A/Album Two/CD2",
        &a2,
        &[(
            "01.flac",
            &[("TITLE", "D2T1"), ("TRACKNUMBER", "1"), ("DISCNUMBER", "2")],
        )],
    );

    album(
        root,
        "Various/Mixtape",
        &[("ALBUM", "Mixtape")],
        &[
            ("01.flac", &[("TITLE", "M1"), ("ARTIST", "Alpha"), ("TRACKNUMBER", "1")]),
            ("02.flac", &[("TITLE", "M2"), ("ARTIST", "Beta"), ("TRACKNUMBER", "2")]),
            ("03.flac", &[("TITLE", "M3"), ("ARTIST", "Gamma"), ("TRACKNUMBER", "3")]),
        ],
    );

    let b = [
        ("ARTIST", "Artist B"),
        ("ALBUMARTIST", "Artist B"),
        ("ALBUM", "Same Title"),
    ];
    album(
        root,
        "Artist B/Deluxe",
        &[
            b[0],
            b[1],
            b[2],
            ("MUSICBRAINZ_ALBUMID", "11111111-1111-1111-1111-111111111111"),
        ],
        &[("01.flac", &[("TITLE", "B1"), ("TRACKNUMBER", "1")])],
    );
    album(
        root,
        "Artist B/Standard",
        &[
            b[0],
            b[1],
            b[2],
            ("MUSICBRAINZ_ALBUMID", "22222222-2222-2222-2222-222222222222"),
        ],
        &[("01.flac", &[("TITLE", "B1"), ("TRACKNUMBER", "1")])],
    );

    TinyFlac::new().write(&root.join("Misc/untagged.flac"));
    TinyMp3::new()
        .frame("TIT2", "Mp3 Song")
        .frame("TPE1", "Mp3 Artist")
        .frame("TALB", "Mp3 Album")
        .txxx("MOOD", "calm")
        .write(&root.join("Misc/song.mp3"));

    write_file(
        &root.join("Playlists/Road.m3u8"),
        b"#EXTM3U\n../Artist A/Album One/01.flac\n",
    );
    FixtureLibrary {
        root: root.to_path_buf(),
        album_one: root.join("Artist A/Album One"),
        playlists_dir: root.join("Playlists"),
    }
}

/// `(size, content hash)` of every file under `dir` (relative paths): to prove nothing changed.
pub fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (u64, u64)> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, (u64, u64)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(base, &p, out);
            } else if let Ok(bytes) = std::fs::read(&p) {
                let mut h = DefaultHasher::new();
                bytes.hash(&mut h);
                out.insert(
                    p.strip_prefix(base).unwrap().to_path_buf(),
                    (bytes.len() as u64, h.finish()),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// Real audio files in the common formats, encoded by GStreamer with tags (title, artist,
/// album, track number). Used to check that tag reading works beyond FLAC and MP3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoded {
    Mp3,
    Vorbis,
    Opus,
    Aac,
    Alac,
    WavPack,
    Flac,
}

impl Encoded {
    pub const ALL: [Encoded; 7] = [
        Encoded::Mp3,
        Encoded::Vorbis,
        Encoded::Opus,
        Encoded::Aac,
        Encoded::Alac,
        Encoded::WavPack,
        Encoded::Flac,
    ];

    pub fn extension(self) -> &'static str {
        match self {
            Encoded::Mp3 => "mp3",
            Encoded::Vorbis => "ogg",
            Encoded::Opus => "opus",
            Encoded::Aac | Encoded::Alac => "m4a",
            Encoded::WavPack => "wv",
            Encoded::Flac => "flac",
        }
    }

    fn chain(self) -> (&'static str, u32, &'static str, &'static [&'static str]) {
        // (raw format, rate, encoder ! muxer, elements needed)
        match self {
            Encoded::Mp3 => (
                "S16LE",
                44100,
                "lamemp3enc ! xingmux ! id3v2mux",
                &["lamemp3enc", "xingmux", "id3v2mux"],
            ),
            Encoded::Vorbis => ("F32LE", 44100, "vorbisenc ! oggmux", &["vorbisenc", "oggmux"]),
            Encoded::Opus => ("S16LE", 48000, "opusenc ! oggmux", &["opusenc", "oggmux"]),
            Encoded::Aac => ("F32LE", 44100, "avenc_aac ! mp4mux", &["avenc_aac", "mp4mux"]),
            Encoded::Alac => ("S16LE", 44100, "avenc_alac ! mp4mux", &["avenc_alac", "mp4mux"]),
            Encoded::WavPack => ("S16LE", 44100, "wavpackenc ! apev2mux", &["wavpackenc", "apev2mux"]),
            Encoded::Flac => ("S16LE", 44100, "flacenc", &["flacenc"]),
        }
    }

    /// Write `secs` seconds of a sine with these tags. `Ok(false)` when an encoder is not
    /// installed (the caller skips the format).
    pub fn write(self, path: &Path, secs: f64, tags: &[(&str, &str)]) -> Result<bool, String> {
        self.encode(path, secs, tags, false)
    }

    /// Like [`Encoded::write`], but MP4 tags stay where mp4mux puts stream tags: in
    /// `moov.trak.udta`, which few taggers handle (a read-only case for the tag editor).
    pub fn write_track_level_mp4_tags(self, path: &Path, secs: f64, tags: &[(&str, &str)]) -> Result<bool, String> {
        self.encode(path, secs, tags, true)
    }

    fn encode(self, path: &Path, secs: f64, tags: &[(&str, &str)], track_level: bool) -> Result<bool, String> {
        use gstreamer as gst;
        use gstreamer::prelude::*;
        gst::init().map_err(|e| e.to_string())?;
        let (raw, rate, chain, needs) = self.chain();
        if needs.iter().any(|e| gst::ElementFactory::find(e).is_none()) {
            return Ok(false);
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tags: Vec<String> = tags
            .iter()
            .map(|(k, v)| {
                if v.chars().all(|c| c.is_ascii_digit()) {
                    format!("{k}=(uint){v}") // numeric tags (track-number) must not be strings
                } else {
                    format!("{k}=\\\"{}\\\"", v.replace('"', ""))
                }
            })
            .collect();
        let buffers = (secs * f64::from(rate) / 1024.0).ceil() as u32;
        // mp4mux puts stream tags in `trak.udta` and global ones in `moov.udta`, where taggers
        // (and lofty) expect them.
        let mp4 = matches!(self, Encoded::Aac | Encoded::Alac) && !track_level;
        let scope = if mp4 { "global" } else { "stream" };
        let desc = format!(
            "audiotestsrc num-buffers={buffers} samplesperbuffer=1024 ! audio/x-raw,format={raw},rate={rate},channels=2 \
             ! taginject scope={scope} tags=\"{}\" ! {chain} ! filesink location=\"{}\"",
            tags.join(","),
            path.display()
        );
        let pipeline = gst::parse::launch(&desc).map_err(|e| e.to_string())?;
        pipeline.set_state(gst::State::Playing).map_err(|e| e.to_string())?;
        let bus = pipeline.bus().ok_or("no bus")?;
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(20),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        let _ = pipeline.set_state(gst::State::Null);
        match msg.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::Eos(_)) => {
                if mp4 {
                    // audiotestsrc's own stream tag still lands in `trak.udta`: blank it out.
                    let mut bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                    free_track_udta(&mut bytes);
                    std::fs::write(path, bytes).map_err(|e| e.to_string())?;
                }
                Ok(true)
            }
            Some(gst::MessageView::Error(e)) => Err(e.error().to_string()),
            _ => Err("encoding timed out".into()),
        }
    }
}

/// Rename every `moov.trak.udta` atom to `free`, so an MP4 has only movie-level tags.
fn free_track_udta(bytes: &mut [u8]) {
    fn walk(b: &mut [u8], start: usize, end: usize, path: &[&[u8; 4]]) {
        let mut at = start;
        while at + 8 <= end {
            let size = u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize;
            if size < 8 || at + size > end {
                return;
            }
            if let Some((want, rest)) = path.split_first()
                && b[at + 4..at + 8] == want[..]
            {
                if rest.is_empty() {
                    b[at + 4..at + 8].copy_from_slice(b"free");
                } else {
                    walk(b, at + 8, at + size, rest);
                }
            }
            at += size;
        }
    }
    let len = bytes.len();
    walk(bytes, 0, len, &[b"moov", b"trak", b"udta"]);
}
