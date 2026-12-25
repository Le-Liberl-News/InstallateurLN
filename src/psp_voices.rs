//! Builds the optional PSP voice pack (`fc_voice.pak` / `sc_voice.pak`, format `SKVP` v1)
//! directly from the PC SoraVoice release (`channel=voices`) or an already-installed PC
//! `voice/` folder — zero extra files stored on GitHub, zero external tools (pure-Rust
//! Ogg Vorbis decoding via `lewton` + 4-bit IMA-ADPCM encoding at 22,050 Hz mono).
//!
//! Streaming write: the 32-bit installer only keeps the `(offset, size)` index table in RAM
//! (~800 KB max) while writing encoded clips straight to `<dest>/SKY_VOICE/<name>.pak`.

use crate::games::Game;
use crate::patch::{self, Shared};
use crate::voices::{self, VoiceRelease};
use lewton::inside_ogg::OggStreamReader;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const TARGET_RATE: u32 = 22_050;
const SKVP_MAGIC: &[u8; 4] = b"SKVP";
const SKVP_VERSION: u32 = 1;

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

/// The voice pack file name expected by our PSP MIPS32 voice engine, if this game supports it.
pub fn pak_name(game: &Game) -> Option<&'static str> {
    if !game.voices || game.psp_disc.is_empty() {
        return None;
    }
    let disc = game.psp_disc;
    let project = game.project.to_ascii_lowercase();
    if disc.contains("ULES-01556") || disc.contains("ULUS-10540") || project.contains("fc") {
        Some("fc_voice.pak")
    } else if disc.contains("ULES-01557")
        || disc.contains("ULUS-10541")
        || project.contains("sc")
        || project.contains("2nd")
    {
        Some("sc_voice.pak")
    } else {
        None
    }
}

/// Parses the 10-digit voice ID table from `ed_voice.dll` (`0x141b48`, stride 11, 0-indexed).
/// Maps lowercase `"ch<10digits>.ogg"` -> list of voice IDs referencing it, and returns `max_vid`.
pub fn parse_voice_table(dll: &[u8]) -> Result<(HashMap<String, Vec<u32>>, u32), String> {
    let needle = b"0010000001\0";
    let start = dll
        .windows(needle.len())
        .position(|w| w == needle)
        .ok_or_else(|| "Table des voix introuvable dans ed_voice.dll.".to_string())?;
    let mut map: HashMap<String, Vec<u32>> = HashMap::with_capacity(65_536);
    let mut vid = 0u32;
    let mut pos = start;
    while pos + 11 <= dll.len() {
        let entry = &dll[pos..pos + 10];
        if dll[pos + 10] != 0 || !entry.iter().all(|b| b.is_ascii_digit()) {
            break;
        }
        let mut name = String::with_capacity(16);
        name.push_str("ch");
        name.push_str(std::str::from_utf8(entry).unwrap());
        name.push_str(".ogg");
        map.entry(name).or_default().push(vid);
        vid += 1;
        pos += 11;
    }
    if vid == 0 {
        return Err("Table des voix vide dans ed_voice.dll.".into());
    }
    Ok((map, vid))
}

/// Encodes mono 16-bit PCM samples into 4-bit IMA-ADPCM (low nibble first, matching PSP decoder).
#[cfg(test)]
pub fn encode_ima_adpcm(pcm: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pcm.len().div_ceil(2));
    resample_and_encode_ima(pcm, TARGET_RATE, &mut out);
    out
}

/// Resamples mono `i16` PCM from `src_rate` to `TARGET_RATE` (22,050 Hz) and encodes it to
/// 4-bit IMA-ADPCM with the 4-byte `<hBB` header (`pred`, `step_idx=0`, `pad=0`) expected
/// by the PSP MIPS32 voice engine, in a single allocation-free fixed-point pass.
fn resample_and_encode_ima(mono: &[i16], src_rate: u32, out: &mut Vec<u8>) {
    out.clear();
    if mono.is_empty() || src_rate == 0 {
        return;
    }
    let out_samples = if src_rate == TARGET_RATE {
        mono.len()
    } else {
        ((mono.len() as u64) * (TARGET_RATE as u64)).div_ceil(src_rate as u64) as usize
    };
    if out_samples == 0 {
        return;
    }
    out.reserve(4 + out_samples.saturating_sub(1).div_ceil(2));

    let first = mono[0];
    let mut pred: i32 = first as i32;
    let mut step_idx: usize = 0;
    // 4-byte IMA-ADPCM clip header matching voix_pak.py & PSP voice_asm.py (<hBB)
    out.extend_from_slice(&first.to_le_bytes());
    out.push(0);
    out.push(0);

    let mut low: u8 = 0;
    let mut has_low = false;

    let mut push_sample = |sample: i32| {
        let step = STEP_TABLE[step_idx];
        let diff = sample - pred;
        let (sign, mut abs_diff) = if diff < 0 { (8u8, -diff) } else { (0u8, diff) };
        let mut nibble = sign;
        let mut vpdiff = step >> 3;
        if abs_diff >= step {
            nibble |= 4;
            abs_diff -= step;
            vpdiff += step;
        }
        if abs_diff >= (step >> 1) {
            nibble |= 2;
            abs_diff -= step >> 1;
            vpdiff += step >> 1;
        }
        if abs_diff >= (step >> 2) {
            nibble |= 1;
            vpdiff += step >> 2;
        }
        if sign != 0 {
            pred -= vpdiff;
        } else {
            pred += vpdiff;
        }
        pred = pred.clamp(-32768, 32767);
        step_idx = (step_idx as i32 + INDEX_TABLE[nibble as usize]).clamp(0, 88) as usize;

        if has_low {
            out.push(low | (nibble << 4));
            has_low = false;
        } else {
            low = nibble;
            has_low = true;
        }
    };

    if src_rate == TARGET_RATE {
        for &s in &mono[1..] {
            push_sample(s as i32);
        }
    } else {
        // 16.16 fixed-point step: (src_rate << 16) / TARGET_RATE
        let step_fp: u64 = ((src_rate as u64) << 16) / (TARGET_RATE as u64);
        let mut pos_fp: u64 = step_fp;
        let last_idx = mono.len() - 1;
        for _ in 1..out_samples {
            let idx = (pos_fp >> 16) as usize;
            let s = if idx < last_idx {
                let frac = (pos_fp & 0xFFFF) as i64;
                let s0 = mono[idx] as i64;
                let s1 = mono[idx + 1] as i64;
                (s0 + (((s1 - s0) * frac) >> 16)) as i32
            } else {
                mono[last_idx] as i32
            };
            push_sample(s);
            pos_fp += step_fp;
        }
    }
    if has_low {
        out.push(low);
    }
}

/// Decodes an Ogg Vorbis clip in memory into reusable scratch buffers and encodes to IMA-ADPCM.
fn encode_ogg_to_ima_buf(
    ogg_bytes: &[u8],
    mono: &mut Vec<i16>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let mut reader =
        OggStreamReader::new(Cursor::new(ogg_bytes)).map_err(|e| format!("ogg: {e}"))?;
    let rate = reader.ident_hdr.audio_sample_rate;
    let channels = (reader.ident_hdr.audio_channels as usize).max(1);
    mono.clear();
    while let Some(packet) = reader
        .read_dec_packet_itl()
        .map_err(|e| format!("vorbis: {e}"))?
    {
        if channels == 1 {
            mono.extend_from_slice(&packet);
        } else if channels == 2 {
            for frame in packet.chunks_exact(2) {
                mono.push(((frame[0] as i32 + frame[1] as i32) >> 1) as i16);
            }
        } else {
            for frame in packet.chunks_exact(channels) {
                let sum: i32 = frame.iter().map(|&s| s as i32).sum();
                mono.push((sum / channels as i32) as i16);
            }
        }
    }
    resample_and_encode_ima(mono, rate, out);
    Ok(())
}

/// Decodes an Ogg Vorbis clip in memory and encodes it to 22,050 Hz mono 4-bit IMA-ADPCM.
#[cfg(test)]
pub fn encode_ogg_to_ima(ogg_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut mono = Vec::with_capacity(65_536);
    let mut out = Vec::with_capacity(32_768);
    encode_ogg_to_ima_buf(ogg_bytes, &mut mono, &mut out)?;
    Ok(out)
}

struct PakWriter {
    writer: BufWriter<File>,
    cursor: u64,
    index: Vec<(u32, u32)>,
}

impl PakWriter {
    fn create(path: &Path, max_vid: u32) -> Result<Self, String> {
        let mut file = File::create(path).map_err(|e| e.to_string())?;
        let data_start = 16u64 + (max_vid as u64) * 8;
        // Reserve header + index table space.
        file.set_len(data_start).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(data_start))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            writer: BufWriter::with_capacity(1 << 20, file),
            cursor: data_start,
            index: vec![(0, 0); max_vid as usize],
        })
    }

    fn write_clip(&mut self, vids: &[u32], ima: &[u8]) -> Result<(), String> {
        if ima.is_empty() {
            return Ok(());
        }
        let offset = u32::try_from(self.cursor)
            .map_err(|_| "Archive voix PSP trop volumineuse (> 4 Go).".to_string())?;
        let size = u32::try_from(ima.len())
            .map_err(|_| "Réplique audio trop volumineuse.".to_string())?;
        self.writer.write_all(ima).map_err(|e| e.to_string())?;
        self.cursor += ima.len() as u64;
        for &vid in vids {
            if let Some(slot) = self.index.get_mut(vid as usize) {
                *slot = (offset, size);
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<u64, String> {
        self.writer.flush().map_err(|e| e.to_string())?;
        let mut file = self.writer.into_inner().map_err(|e| e.to_string())?;
        let max_vid = self.index.len() as u32;
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(SKVP_MAGIC);
        hdr[4..8].copy_from_slice(&SKVP_VERSION.to_le_bytes());
        hdr[8..12].copy_from_slice(&max_vid.to_le_bytes());
        hdr[12..16].copy_from_slice(&0u32.to_le_bytes());
        file.write_all(&hdr).map_err(|e| e.to_string())?;

        let mut table = Vec::with_capacity(self.index.len() * 8);
        for &(off, sz) in &self.index {
            table.extend_from_slice(&off.to_le_bytes());
            table.extend_from_slice(&sz.to_le_bytes());
        }
        file.write_all(&table).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        Ok(self.cursor)
    }
}

/// Resolves `<dest>/SKY_VOICE/<pak>` without nesting `SKY_VOICE/SKY_VOICE`.
fn target_path(dest: &Path, pak: &str) -> PathBuf {
    let is_sky_voice = dest
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case("SKY_VOICE"))
        .unwrap_or(false);
    if is_sky_voice {
        dest.join(pak)
    } else {
        dest.join("SKY_VOICE").join(pak)
    }
}

fn cancelled(progress: &Shared) -> bool {
    progress.lock().unwrap().cancel
}

/// Builds `<dest>/SKY_VOICE/<fc|sc>_voice.pak` from either an already-installed PC `voice/`
/// folder (0 download) or the PC SoraVoice release zips (`channel=voices`).
pub fn build_pack(
    game: &Game,
    dest: &Path,
    pc_folder: Option<&Path>,
    voices_release: Option<&VoiceRelease>,
    progress: &Shared,
) -> Result<(String, PathBuf), String> {
    let pak = pak_name(game)
        .ok_or_else(|| "Ce jeu ne dispose pas du mod voix PSP.".to_string())?;
    let target = target_path(dest, pak);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let part = target.with_extension("pak.part");
    let _ = fs::remove_file(&part);

    // Prefer an already-installed PC voice/ folder to avoid re-downloading 1+ GB.
    let local_voice = pc_folder
        .map(|f| f.join("voice"))
        .filter(|v| v.join("ed_voice.dll").is_file() && v.join("ogg").is_dir());

    let result = if let Some(voice_dir) = local_voice {
        build_from_local_dir(&voice_dir, &part, progress)
    } else {
        let release = voices_release.ok_or_else(|| {
            "Les voix PC de ce jeu ne sont pas encore disponibles sur la plateforme.".to_string()
        })?;
        build_from_release(game, release, &part, progress)
    };

    match result {
        Ok((encoded, bytes)) => {
            if target.exists() {
                let _ = fs::remove_file(&target);
            }
            fs::rename(&part, &target).map_err(|e| e.to_string())?;
            let mb = bytes / (1024 * 1024);
            let msg = format!(
                "Pack voix PSP créé ({encoded} répliques, {mb} Mo) : {} — copiez le dossier SKY_VOICE dans PSP/SAVEDATA/.",
                target.display()
            );
            Ok((msg, target))
        }
        Err(err) => {
            let _ = fs::remove_file(&part);
            Err(err)
        }
    }
}

fn build_from_local_dir(
    voice_dir: &Path,
    part: &Path,
    progress: &Shared,
) -> Result<(u64, u64), String> {
    patch::report(progress, "Conversion voix PSP", "Lecture de ed_voice.dll…", 0, 0);
    let dll = fs::read(voice_dir.join("ed_voice.dll")).map_err(|e| e.to_string())?;
    let (table, max_vid) = parse_voice_table(&dll)?;

    let ogg_dir = voice_dir.join("ogg");
    let mut jobs: Vec<(PathBuf, Vec<u32>)> = Vec::new();
    for entry in fs::read_dir(&ogg_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if let Some(vids) = table.get(&name) {
            jobs.push((entry.path(), vids.clone()));
        }
    }
    let total = jobs.len() as u64;
    if total == 0 {
        return Err("Aucune réplique .ogg trouvée dans le dossier voice/ogg.".into());
    }
    let writer = Mutex::new(PakWriter::create(part, max_vid)?);
    let next = AtomicUsize::new(0);
    let done = AtomicU64::new(0);
    let encoded = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let failed: Mutex<Option<String>> = Mutex::new(None);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 16);

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                let mut raw = Vec::with_capacity(64 * 1024);
                let mut mono = Vec::with_capacity(65_536);
                let mut ima = Vec::with_capacity(32_768);
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    if cancelled(progress) {
                        stop.store(true, Ordering::Relaxed);
                        return;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some((path, vids)) = jobs.get(idx) else {
                        return;
                    };
                    raw.clear();
                    let read_ok = File::open(path).and_then(|mut f| f.read_to_end(&mut raw)).is_ok();
                    if read_ok && encode_ogg_to_ima_buf(&raw, &mut mono, &mut ima).is_ok() {
                        if let Err(e) = writer.lock().unwrap().write_clip(vids, &ima) {
                            *failed.lock().unwrap() = Some(e);
                            stop.store(true, Ordering::Relaxed);
                            return;
                        }
                        encoded.fetch_add(1, Ordering::Relaxed);
                    }
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n % 64 == 0 || n == total {
                        patch::report(
                            progress,
                            "Conversion voix PSP",
                            &format!("{n} / {total} répliques"),
                            n,
                            total,
                        );
                    }
                }
            });
        }
    });

    if let Some(err) = failed.into_inner().unwrap() {
        return Err(err);
    }
    if cancelled(progress) {
        return Err("Conversion annulée.".into());
    }
    let bytes = writer.into_inner().unwrap().finish()?;
    Ok((encoded.load(Ordering::Relaxed), bytes))
}

fn build_from_release(
    game: &Game,
    release: &VoiceRelease,
    part: &Path,
    progress: &Shared,
) -> Result<(u64, u64), String> {
    let work = patch::data_dir().join("voix").join(game.project);
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let count = release.files.len() as u64;
    {
        let mut st = progress.lock().unwrap();
        st.files = count + 1;
        st.install_fraction = Some(0.0);
    }

    // 1. Download all PC voice zips (reusing cached intact archives).
    let mut archives = Vec::with_capacity(release.files.len());
    for (index, file) in release.files.iter().enumerate() {
        progress.lock().unwrap().file = index as u64;
        let step = format!("{} ({}/{})", file.name, index + 1, count);
        let archive = work.join(&file.name);
        if file.sha256.is_empty() || patch::sha256(&archive) != file.sha256 {
            patch::download(
                &format!("{}&asset={}", voices::url(game.project), file.name),
                &archive,
                file.size,
                &step,
                progress,
            )?;
            if !file.sha256.is_empty() && patch::sha256(&archive) != file.sha256 {
                let _ = fs::remove_file(&archive);
                return Err(format!("{} : fichier incomplet ou altéré, réessayez", file.name));
            }
        }
        archives.push(archive);
    }

    // 2. Locate `ed_voice.dll` inside the archives and build the Ogg -> VId map.
    progress.lock().unwrap().file = count;
    patch::report(progress, "Conversion voix PSP", "Lecture de ed_voice.dll…", 0, 0);
    let mut dll_bytes = None;
    for archive in &archives {
        let mut zip = zip::ZipArchive::new(BufReader::new(
            File::open(archive).map_err(|e| e.to_string())?,
        ))
        .map_err(|e| e.to_string())?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
            if entry
                .name()
                .ok()
                .and_then(|n| n.rsplit(['/', '\\']).next().map(|s| s.eq_ignore_ascii_case("ed_voice.dll")))
                .unwrap_or(false)
            {
                let mut buf = Vec::with_capacity(entry.size() as usize);
                entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                dll_bytes = Some(buf);
                break;
            }
        }
        if dll_bytes.is_some() {
            break;
        }
    }
    let dll = dll_bytes
        .ok_or_else(|| "ed_voice.dll introuvable dans les archives voix PC.".to_string())?;
    let (table, max_vid) = parse_voice_table(&dll)?;

    // 3. Collect matching zip entry indices per archive so worker threads read directly from zip.
    let mut archive_jobs: Vec<(PathBuf, Vec<(usize, Vec<u32>)>)> = Vec::with_capacity(archives.len());
    let mut total = 0u64;
    for archive in &archives {
        let mut zip = zip::ZipArchive::new(BufReader::new(
            File::open(archive).map_err(|e| e.to_string())?,
        ))
        .map_err(|e| e.to_string())?;
        let mut entries = Vec::new();
        for i in 0..zip.len() {
            let entry = zip.by_index_raw(i).map_err(|e| e.to_string())?;
            if let Ok(name) = entry.name()
                && let Some(fname) = name.rsplit(['/', '\\']).next()
            {
                let lower = fname.to_ascii_lowercase();
                if let Some(vids) = table.get(&lower) {
                    entries.push((i, vids.clone()));
                }
            }
        }
        total += entries.len() as u64;
        archive_jobs.push((archive.clone(), entries));
    }
    if total == 0 {
        return Err("Aucune réplique .ogg correspondante dans les archives voix.".into());
    }

    let writer = Mutex::new(PakWriter::create(part, max_vid)?);
    let done = AtomicU64::new(0);
    let encoded = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let failed: Mutex<Option<String>> = Mutex::new(None);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 16);

    for (archive_path, entries) in &archive_jobs {
        if entries.is_empty() || stop.load(Ordering::Relaxed) {
            continue;
        }
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let Ok(file) = File::open(archive_path) else { return };
                    let Ok(mut zip) = zip::ZipArchive::new(BufReader::with_capacity(1 << 16, file))
                    else {
                        return;
                    };
                    let mut raw = Vec::with_capacity(64 * 1024);
                    let mut mono = Vec::with_capacity(65_536);
                    let mut ima = Vec::with_capacity(32_768);
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        if cancelled(progress) {
                            stop.store(true, Ordering::Relaxed);
                            return;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some((zip_index, vids)) = entries.get(idx) else {
                            return;
                        };
                        raw.clear();
                        let read_ok = zip
                            .by_index(*zip_index)
                            .and_then(|mut e| e.read_to_end(&mut raw).map_err(zip::result::ZipError::Io))
                            .is_ok();
                        if read_ok && encode_ogg_to_ima_buf(&raw, &mut mono, &mut ima).is_ok() {
                            if let Err(e) = writer.lock().unwrap().write_clip(vids, &ima) {
                                *failed.lock().unwrap() = Some(e);
                                stop.store(true, Ordering::Relaxed);
                                return;
                            }
                            encoded.fetch_add(1, Ordering::Relaxed);
                        }
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if n % 64 == 0 || n == total {
                            patch::report(
                                progress,
                                "Conversion voix PSP",
                                &format!("{n} / {total} répliques"),
                                n,
                                total,
                            );
                        }
                    }
                });
            }
        });
    }

    if let Some(err) = failed.into_inner().unwrap() {
        return Err(err);
    }
    if cancelled(progress) {
        return Err("Conversion annulée.".into());
    }
    let bytes = writer.into_inner().unwrap().finish()?;
    // Clean up downloaded zip caches once the pack succeeded.
    for archive in &archives {
        let _ = fs::remove_file(archive);
    }
    Ok((encoded.load(Ordering::Relaxed), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_voice_table_and_writes_skvp_v1() {
        let mut dll = vec![0u8; 64];
        dll.extend_from_slice(b"0010000001\0");
        dll.extend_from_slice(b"0010000002\0");
        dll.extend_from_slice(b"notdigits!\0");
        let (table, max_vid) = parse_voice_table(&dll).unwrap();
        assert_eq!(max_vid, 2);
        assert_eq!(table.get("ch0010000001.ogg"), Some(&vec![0]));
        assert_eq!(table.get("ch0010000002.ogg"), Some(&vec![1]));

        let pcm: Vec<i16> = (0..100).map(|i| ((i as f32 * 0.2).sin() * 12000.0) as i16).collect();
        let ima = encode_ima_adpcm(&pcm);
        // 4-byte <hBB header + ceil(99 / 2) = 54 bytes
        assert_eq!(ima.len(), 54);
        assert_eq!(i16::from_le_bytes([ima[0], ima[1]]), pcm[0]);
        assert_eq!(ima[2], 0);
        assert_eq!(ima[3], 0);

        let dir = std::env::temp_dir().join(format!("ln-psp-voices-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let pak = dir.join("test.pak");
        let mut writer = PakWriter::create(&pak, max_vid).unwrap();
        writer.write_clip(&[1], &ima).unwrap();
        let total = writer.finish().unwrap();
        assert_eq!(total, 16 + 2 * 8 + 54);

        let data = fs::read(&pak).unwrap();
        assert_eq!(&data[0..4], b"SKVP");
        assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(data[8..12].try_into().unwrap()), 2);
        // vid 0 absent -> (0, 0)
        assert_eq!(u32::from_le_bytes(data[16..20].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(data[20..24].try_into().unwrap()), 0);
        // vid 1 present -> (32, 54)
        assert_eq!(u32::from_le_bytes(data[24..28].try_into().unwrap()), 32);
        assert_eq!(u32::from_le_bytes(data[28..32].try_into().unwrap()), 54);
        assert_eq!(&data[32..86], &ima[..]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn target_path_avoids_double_sky_voice() {
        assert_eq!(
            target_path(Path::new("D:/PSP/SAVEDATA"), "fc_voice.pak"),
            PathBuf::from("D:/PSP/SAVEDATA/SKY_VOICE/fc_voice.pak")
        );
        assert_eq!(
            target_path(Path::new("D:/PSP/SAVEDATA/SKY_VOICE"), "fc_voice.pak"),
            PathBuf::from("D:/PSP/SAVEDATA/SKY_VOICE/fc_voice.pak")
        );
    }

    #[test]
    #[ignore]
    fn decodes_real_steam_fc_ogg() {
        let ogg = fs::read(
            r"C:\Program Files (x86)\Steam\steamapps\common\Trails in the Sky FC\voice\ogg\ch0010000002.ogg",
        )
        .unwrap();
        let ima = encode_ogg_to_ima(&ogg).unwrap();
        assert!(ima.len() > 5000, "unexpected IMA size: {}", ima.len());
    }
}
