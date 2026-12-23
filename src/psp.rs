//! A game's PSP version (Sky FC, SC): the player's own ISO, recognised by its SHA-1, is read only; the
//! French copy is written beside it. The patch (PatchFC, psp/livraison.py) holds only what is new:
//!
//! - psp.json: the ISO expected, the final size, and the pieces to write: `a`, `n` where and how much, `de` the
//!   original's bytes it is made from, `ops` its first copy and how many, `sha256` its result;
//! - copies: (0 from the original's piece, 1 from `nouveau`; where; how much), 32-bit little-endian;
//! - nouveau: the French data, each once.
//!
//! A game on several discs (SC) has one patch for all: psp.json is then {"disques": [one per disc]}, over the same
//! copies and nouveau. The player gives one disc at a time, in any order.
//!
//! The ISO (1.4 GB) is never held in memory: the installer is a 32-bit program.

use crate::patch::{self, Shared};
use serde::Deserialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const STEPS: u64 = 3;

/// The version the platform serves.
#[derive(Clone, Deserialize)]
pub struct Release {
    pub tag: String,
    /// "2026.12.22.1030"
    pub version: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
}

impl Release {
    /// « 22/12/2026 »
    pub fn date(&self) -> String {
        let parts: Vec<&str> = self.version.split('.').collect();
        if parts.len() < 3 { self.version.clone() } else { format!("{}/{}/{}", parts[2], parts[1], parts[0]) }
    }
}

#[derive(Deserialize)]
struct Piece {
    a: u64,
    n: u64,
    de: (u64, u64),
    ops: (usize, usize),
    sha256: String,
}

#[derive(Deserialize)]
struct Plan {
    jeu: String,
    sha1: String,
    taille: u64,
    morceaux: Vec<Piece>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Plans {
    Several { disques: Vec<Plan> },
    One(Plan),
}

fn plans(text: &str) -> Result<Vec<Plan>, String> {
    let read: Plans = serde_json::from_str(text).map_err(|error| format!("psp.json : {error}"))?;
    Ok(match read {
        Plans::Several { disques } => disques,
        Plans::One(plan) => vec![plan],
    })
}

fn url(project: &str) -> String {
    format!("{}?project={project}&channel=psp", patch::api())
}

/// The PSP patch the platform serves for a project; None when there is none.
pub fn release(project: &str) -> Result<Option<Release>, String> {
    let response = ureq::get(&url(project)).header("User-Agent", "InstallateurLiberlNews").config().http_status_as_error(false).build().call();
    let response = response.map_err(|error| error.to_string())?;
    if matches!(response.status().as_u16(), 400 | 404) {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let text = response.into_body().read_to_string().map_err(|error| error.to_string())?;
    serde_json::from_str(&text).map(Some).map_err(|error| error.to_string())
}

/// Where the French copy goes: « Mon jeu [FR].iso », beside the original.
pub fn output(iso: &Path) -> PathBuf {
    let stem = iso.file_stem().map(|stem| stem.to_string_lossy().to_string()).unwrap_or_default();
    iso.with_file_name(format!("{stem} [FR].iso"))
}

fn stage(progress: &Shared, index: u64) {
    let mut state = progress.lock().unwrap();
    state.file = index;
    state.files = STEPS;
    state.done = 0;
    state.total = 0;
}

fn stopped(progress: &Shared) -> Result<(), String> {
    if progress.lock().unwrap().cancel { Err(patch::CANCELLED.into()) } else { Ok(()) }
}

/// Checks the ISO, downloads the patch, writes the French copy. Returns the message and that copy.
pub fn install(project: &str, release: &Release, iso: &Path, progress: &Shared) -> Result<(String, PathBuf), String> {
    let work = patch::data_dir().join("psp");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|error| error.to_string())?;
    progress.lock().unwrap().cancellable = true;
    let result = (|| {
        let asset = |name: &str| format!("{}&tag={}&asset={name}", url(project), release.tag);
        stage(progress, 0);
        patch::report(progress, "Vérification", "", 0, 0);
        let disc = recognise(iso, &plans(&patch::download_text(&asset("psp.json"))?)?, progress)?;
        stage(progress, 1);
        let archive = work.join("psp.zip");
        patch::download(&asset(&release.name), &archive, release.size, "patch PSP", progress)?;
        if !release.sha256.is_empty() && patch::sha256(&archive) != release.sha256 {
            return Err("Le patch téléchargé est abîmé : réessayez.".to_string());
        }
        stage(progress, 2);
        apply(iso, &archive, disc, &output(iso), &work, progress)
    })();
    let _ = fs::remove_dir_all(&work);
    let target = result?;
    let name = target.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    Ok((format!("Version PSP prête : {name}."), target))
}

/// Which of the patch's discs this is.
fn recognise(iso: &Path, plans: &[Plan], progress: &Shared) -> Result<usize, String> {
    let mut file = File::open(iso).map_err(|error| format!("{} : {error}", iso.display()))?;
    let total = file.metadata().map_err(|error| error.to_string())?.len();
    let name = iso.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 1 << 20];
    let (mut done, mut start) = (0u64, Vec::new());
    loop {
        stopped(progress)?;
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        if start.len() < 2 << 20 {
            start.extend_from_slice(&buffer[..read]);
            if let Some(why) = compressed(&start) {
                return Err(why);
            }
        }
        hasher.update(&buffer[..read]);
        done += read as u64;
        patch::report(progress, "Vérification", &name, done, total);
    }
    let hash = hex::encode(hasher.finalize());
    if let Some(index) = plans.iter().position(|plan| plan.sha1.to_lowercase() == hash) {
        return Ok(index);
    }
    let mut expected: Vec<&str> = plans.iter().map(|plan| plan.jeu.as_str()).collect();
    expected.dedup();
    let names = expected.join(" ou ");
    // ULES, NPUH: the third letter is the region.
    let region = if names.as_bytes().get(2) == Some(&b'U') { "américaine" } else { "européenne" };
    Err(match disc(&start) {
        Some(found) if !expected.contains(&found.as_str()) => format!("Ce disque est {found}. Il faut la version {region}, {names}."),
        Some(found) => format!("Cet ISO {found} a été modifié ou est incomplet : il faut la copie d'origine du jeu."),
        None => format!("Ce fichier n'est pas l'ISO de la version {region} du jeu, {names}."),
    })
}

/// Compressed copies are another file than the disc.
fn compressed(start: &[u8]) -> Option<String> {
    let kind = [(&b"CISO"[..], ".cso"), (b"ZISO", ".zso"), (b"JISO", ".jso"), (b"MComprHD", ".chd")].into_iter().find(|(magic, _)| start.starts_with(magic))?.1;
    Some(format!("Ce fichier est une copie compressée ({kind}) : convertissez-la d'abord en .iso."))
}

/// The disc's identifier, as the console reads it ("ULES-01556").
fn disc(start: &[u8]) -> Option<String> {
    start.windows(11).find_map(|text| {
        let named = [&b"UL"[..], b"UC", b"NP"].iter().any(|prefix| text.starts_with(prefix)) && text[2..4].iter().all(u8::is_ascii_uppercase);
        (named && text[4] == b'-' && text[5..10].iter().all(u8::is_ascii_digit) && text[10] == b'|').then(|| String::from_utf8_lossy(&text[..10]).to_string())
    })
}

/// Writes the French copy under a temporary name, each piece checked, then gives it its name.
fn apply(iso: &Path, archive: &Path, disc: usize, target: &Path, work: &Path, progress: &Shared) -> Result<PathBuf, String> {
    let partial = target.with_extension("iso.part");
    let result = write_copy(iso, archive, disc, &partial, work, progress).and_then(|()| {
        if target.exists() {
            fs::remove_file(target).map_err(|error| format!("{} : {error}", target.display()))?;
        }
        fs::rename(&partial, target).map_err(|error| format!("{} : {error}", target.display()))
    });
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result.map(|()| target.to_path_buf())
}

fn write_copy(iso: &Path, archive: &Path, disc: usize, partial: &Path, work: &Path, progress: &Shared) -> Result<(), String> {
    let text = |error: std::io::Error| error.to_string();
    let mut zip = zip::ZipArchive::new(File::open(archive).map_err(text)?).map_err(|error| format!("archive du patch : {error}"))?;
    let mut plan = String::new();
    zip.by_name("psp.json").map_err(|error| error.to_string())?.read_to_string(&mut plan).map_err(text)?;
    let mut discs = plans(&plan)?;
    if disc >= discs.len() {
        return Err("Le patch ne correspond pas à cet ISO.".into());
    }
    let plan = discs.swap_remove(disc);
    let mut copies = Vec::new();
    zip.by_name("copies").map_err(|error| error.to_string())?.read_to_end(&mut copies).map_err(text)?;
    let fresh_path = work.join("nouveau");
    std::io::copy(&mut zip.by_name("nouveau").map_err(|error| error.to_string())?, &mut File::create(&fresh_path).map_err(text)?).map_err(text)?;
    let mut fresh = File::open(&fresh_path).map_err(text)?;
    let mut original = File::open(iso).map_err(text)?;
    let mut output = File::create(partial).map_err(|error| format!("{} : {error}", partial.display()))?;
    let size = original.metadata().map_err(text)?.len();
    // The whole place is taken at once: a full disk is known now.
    output.set_len(plan.taille.max(size)).map_err(|error| format!("Place insuffisante à côté de l'ISO ({error})."))?;
    let total = size + plan.morceaux.iter().map(|piece| piece.n).sum::<u64>();
    let (mut done, mut buffer) = (0u64, vec![0u8; 4 << 20]);
    loop {
        stopped(progress)?;
        let read = original.read(&mut buffer).map_err(text)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read]).map_err(|error| format!("écriture de la copie : {error}"))?;
        done += read as u64;
        patch::report(progress, "Traduction", "copie du jeu", done, total);
    }
    output.set_len(plan.taille).map_err(text)?;
    let wrong = || "Le patch ne correspond pas à cet ISO.".to_string();
    let (mut source, mut result) = (Vec::new(), Vec::new());
    for piece in &plan.morceaux {
        stopped(progress)?;
        read_at(&mut original, piece.de.0, piece.de.1, &mut source)?;
        result.clear();
        let from = piece.ops.0 * 12;
        for copy in copies.get(from..from + piece.ops.1 * 12).ok_or_else(wrong)?.chunks_exact(12) {
            let field = |index: usize| u32::from_le_bytes(copy[index..index + 4].try_into().unwrap()) as usize;
            let (new, at, length) = (field(0) == 1, field(4), field(8));
            if new {
                let before = result.len();
                fresh.seek(SeekFrom::Start(at as u64)).map_err(text)?;
                result.resize(before + length, 0);
                fresh.read_exact(&mut result[before..]).map_err(text)?;
            } else {
                result.extend_from_slice(source.get(at..at + length).ok_or_else(wrong)?);
            }
        }
        if result.len() as u64 != piece.n || hex::encode(Sha256::digest(&result)) != piece.sha256 {
            return Err(wrong());
        }
        output.seek(SeekFrom::Start(piece.a)).map_err(text)?;
        output.write_all(&result).map_err(|error| format!("écriture de la copie : {error}"))?;
        done += piece.n;
        patch::report(progress, "Traduction", "textes et images", done, total);
    }
    output.sync_all().map_err(text)
}

fn read_at(file: &mut File, at: u64, length: u64, into: &mut Vec<u8>) -> Result<(), String> {
    into.resize(length as usize, 0);
    file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(into)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ln-psp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn archive(path: &Path, plan: &str, copies: &[[u32; 3]], fresh: &[u8]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        let copies: Vec<u8> = copies.iter().flatten().flat_map(|value| value.to_le_bytes()).collect();
        for (name, bytes) in [("psp.json", plan.as_bytes()), ("copies", &copies), ("nouveau", fresh)] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn writes_a_checked_copy_and_leaves_the_original() {
        let folder = folder("copie");
        let (iso, zip) = (folder.join("Jeu.iso"), folder.join("p.zip"));
        fs::write(&iso, b"0123456789").unwrap();
        // "45" + "FR" + "6" at 8: longer than the original.
        let piece = |hash: String| format!(r#"{{"jeu":"ULES-01556","sha1":"","taille":13,"morceaux":[{{"a":8,"n":5,"de":[4,4],"ops":[0,3],"sha256":"{hash}"}}]}}"#);
        archive(&zip, &piece(hex::encode(Sha256::digest(b"45FR6"))), &[[0, 0, 2], [1, 1, 2], [0, 2, 1]], b"xFRx");
        let target = apply(&iso, &zip, 0, &output(&iso), &folder, &Shared::default()).unwrap();
        assert_eq!(target.file_name().unwrap(), "Jeu [FR].iso");
        assert_eq!(fs::read(&target).unwrap(), b"0123456745FR6");
        assert_eq!(fs::read(&iso).unwrap(), b"0123456789");
        // A piece that is not what was built: nothing is left, and the last good copy stays.
        archive(&zip, &piece("00".into()), &[[0, 0, 2], [1, 1, 2], [0, 2, 1]], b"xFRx");
        assert!(apply(&iso, &zip, 0, &target, &folder, &Shared::default()).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"0123456745FR6");
        assert!(!folder.join("Jeu [FR].iso.part").exists());
        // Two discs in one patch, over the same French data.
        let several = format!(r#"{{"disques":[{},{}]}}"#, piece("00".into()), piece(hex::encode(Sha256::digest(b"45FR6"))));
        archive(&zip, &several, &[[0, 0, 2], [1, 1, 2], [0, 2, 1]], b"xFRx");
        apply(&iso, &zip, 1, &target, &folder, &Shared::default()).unwrap();
        assert!(apply(&iso, &zip, 2, &target, &folder, &Shared::default()).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn says_why_a_file_is_refused() {
        let folder = folder("refus");
        let file = folder.join("a.iso");
        let plan = |jeu: &str, good: &[u8]| Plan { jeu: jeu.into(), sha1: hex::encode(Sha1::digest(good)), taille: 0, morceaux: Vec::new() };
        let discs = [plan("ULES-01556", b"le bon"), plan("ULES-01557", b"le second")];
        assert_eq!({ fs::write(&file, b"le second").unwrap(); recognise(&file, &discs, &Shared::default()) }, Ok(1));
        let why = |bytes: &[u8]| {
            fs::write(&file, bytes).unwrap();
            recognise(&file, &discs[..1], &Shared::default()).err().unwrap_or_default()
        };
        assert_eq!(why(b"le bon"), "");
        assert!(why(b"CISO....").contains(".cso"));
        assert!(why(b"....ULUS-10540|0000").contains("Ce disque est ULUS-10540"));
        assert!(why(b"....ULES-01556|0000").contains("modifié"));
        assert!(why(b"autre chose").contains("n'est pas l'ISO"));
        fs::remove_dir_all(folder).unwrap();
    }

    /// The real ISO and patch (PSP_ISO, PSP_ZIP), the copy written to PSP_OUT.
    #[test]
    #[ignore]
    fn real_iso() {
        let path = |name: &str| PathBuf::from(std::env::var(name).expect(name));
        let folder = folder("vrai");
        let start = std::time::Instant::now();
        let mut plan = String::new();
        zip::ZipArchive::new(File::open(path("PSP_ZIP")).unwrap()).unwrap().by_name("psp.json").unwrap().read_to_string(&mut plan).unwrap();
        let disc = recognise(&path("PSP_ISO"), &plans(&plan).unwrap(), &Shared::default()).unwrap();
        println!("reconnu en {:?}", start.elapsed());
        apply(&path("PSP_ISO"), &path("PSP_ZIP"), disc, &path("PSP_OUT"), &folder, &Shared::default()).unwrap();
        println!("écrit en {:?}", start.elapsed());
        fs::remove_dir_all(folder).unwrap();
    }
}
