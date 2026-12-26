//! A game's remake (Trails in the Sky 1st Chapter for Sky FC): our French laid beside the game as loose files, which it
//! reads before its own archives (pac/steam/*.pac), as mods do. The patch (PatchFC, remake/livraison.py) holds only what
//! is new: each file is rebuilt from the player's own archives, never modified, and removing the files gives the game back.
//!
//! - remake.json: the files to write: `f` where, `de` the archive and the name inside it (none: all is new), `sha0` that
//!   original's hash, `n` the size, `ops` the first copy and how many, `sha256` the result's (when it could be known);
//! - copies: (0 from the original, 1 from `nouveau`; where; how much), 32-bit little-endian;
//! - nouveau: the French data, each once.

use crate::patch::{self, Shared};
use crate::psp::{self, Release};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

pub const CHANNEL: &str = "remake";
/// What we wrote in the game's folder; the files of another mod we replaced are kept in KEPT.
const RECORD: &str = "liberlnews_remake.json";
const KEPT: &str = "liberlnews_remake_avant";
/// Written there first, moved in place once every file is right.
const WORK: &str = "liberlnews_remake.part";

#[derive(Deserialize)]
struct Piece {
    f: String,
    de: Option<(String, String)>,
    sha0: Option<String>,
    n: usize,
    ops: (usize, usize),
    #[serde(default)]
    sha256: String,
}

#[derive(Deserialize)]
struct Plan {
    fichiers: Vec<Piece>,
}

#[derive(Serialize, Deserialize, Default)]
struct Record {
    tag: String,
    version: String,
    fichiers: Vec<String>,
}

fn record(folder: &Path) -> Option<Record> {
    serde_json::from_str(&fs::read_to_string(folder.join(RECORD)).ok()?).ok()
}

fn keep(folder: &Path, record: &Record) -> Result<(), String> {
    fs::write(folder.join(RECORD), serde_json::to_string(record).map_err(|error| error.to_string())?).map_err(|error| denied(folder, error))
}

/// The tag and the number of the version installed in this folder.
pub fn installed(folder: &Path) -> Option<(String, String)> {
    record(folder).filter(|record| !record.version.is_empty()).map(|record| (record.tag, record.version))
}

fn denied(folder: &Path, error: std::io::Error) -> String {
    format!("{} : {error}", folder.display())
}

fn stopped(progress: &Shared) -> Result<(), String> {
    if progress.lock().unwrap().cancel { Err(patch::CANCELLED.into()) } else { Ok(()) }
}

/// A path of the patch under the game's folder; nothing may leave it.
fn inside(folder: &Path, name: &str) -> Result<PathBuf, String> {
    let path = Path::new(name);
    if name.contains(['\\', ':']) || !path.components().all(|part| matches!(part, Component::Normal(_))) {
        return Err("Le patch est abîmé.".into());
    }
    Ok(folder.join(path))
}

/// One of the game's archives: a table of names, then the files as they are.
struct Archive {
    file: File,
    files: HashMap<String, (u64, usize)>,
}

impl Archive {
    fn open(path: &Path) -> Result<Self, String> {
        let wrong = || format!("{} est illisible.", path.display());
        let mut file = File::open(path).map_err(|error| format!("{} : {error}", path.display()))?;
        let length = file.metadata().map_err(|error| error.to_string())?.len();
        let mut head = [0u8; 16];
        file.read_exact(&mut head).map_err(|_| wrong())?;
        let count = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        if count == 0 || count as u64 * 32 > length {
            return Err(wrong());
        }
        let mut table = vec![0u8; count * 32];
        file.read_exact(&mut table).map_err(|_| wrong())?;
        let entries: Vec<[u64; 4]> = table.chunks_exact(32).map(|row| std::array::from_fn(|i| u64::from_le_bytes(row[i * 8..i * 8 + 8].try_into().unwrap()))).collect();
        // The names lie between the table and the first file.
        let start = 16 + table.len() as u64;
        let first = entries.iter().map(|entry| entry[3]).min().unwrap_or(0);
        if first < start || first > length || first - start > 64 << 20 {
            return Err(wrong());
        }
        let mut names = vec![0u8; (first - start) as usize];
        file.read_exact(&mut names).map_err(|_| wrong())?;
        let mut files = HashMap::with_capacity(count);
        for [_, name, size, at] in entries {
            let text = name.checked_sub(start).and_then(|from| names.get(from as usize..)).ok_or_else(wrong)?;
            let end = text.iter().position(|byte| *byte == 0).ok_or_else(wrong)?;
            if at.checked_add(size).is_none_or(|end| end > length) {
                return Err(wrong());
            }
            files.insert(String::from_utf8_lossy(&text[..end]).to_string(), (at, size as usize));
        }
        Ok(Self { file, files })
    }

    fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let Some(&(at, size)) = self.files.get(name) else { return Ok(None) };
        let mut bytes = vec![0u8; size];
        self.file.seek(SeekFrom::Start(at)).and_then(|_| self.file.read_exact(&mut bytes)).map_err(|error| error.to_string())?;
        Ok(Some(bytes))
    }
}

/// Where the store put the archives: pac/steam, or the folder of another store.
fn archives(folder: &Path) -> Result<PathBuf, String> {
    let pac = folder.join("pac");
    let mut places = vec![pac.join("steam")];
    places.extend(fs::read_dir(&pac).into_iter().flatten().flatten().map(|entry| entry.path()));
    places.into_iter().find(|place| place.join("script_fr.pac").is_file()).ok_or_else(|| "Les archives françaises du jeu (script_fr.pac) sont introuvables.".to_string())
}

/// Rebuilds every file of the patch under `target`.
fn build(folder: &Path, archive: &Path, target: &Path, progress: &Shared) -> Result<Vec<String>, String> {
    let text = |error: std::io::Error| error.to_string();
    let mut zip = zip::ZipArchive::new(File::open(archive).map_err(text)?).map_err(|error| format!("archive du patch : {error}"))?;
    let mut plan = String::new();
    zip.by_name("remake.json").map_err(|error| error.to_string())?.read_to_string(&mut plan).map_err(text)?;
    let plan: Plan = serde_json::from_str(&plan).map_err(|error| format!("remake.json : {error}"))?;
    let mut copies = Vec::new();
    zip.by_name("copies").map_err(|error| error.to_string())?.read_to_end(&mut copies).map_err(text)?;
    // Kept on disk: the pictures are many, and the installer is a 32-bit program.
    let fresh_path = target.join("nouveau.tmp");
    std::io::copy(&mut zip.by_name("nouveau").map_err(|error| error.to_string())?, &mut File::create(&fresh_path).map_err(text)?).map_err(text)?;
    let mut fresh = File::open(&fresh_path).map_err(text)?;
    let place = archives(folder)?;
    let mut opened: HashMap<String, Archive> = HashMap::new();
    let total = plan.fichiers.len() as u64;
    let mut written = Vec::new();
    for (index, piece) in plan.fichiers.iter().enumerate() {
        stopped(progress)?;
        patch::report(progress, "Traduction", piece.f.rsplit('/').next().unwrap_or(&piece.f), index as u64, total);
        let source = match &piece.de {
            None => Vec::new(),
            Some((pac, name)) => {
                if !opened.contains_key(pac) {
                    opened.insert(pac.clone(), Archive::open(&inside(&place, pac)?)?);
                }
                let bytes = opened.get_mut(pac).unwrap().read(name)?.unwrap_or_default();
                if piece.sha0.as_deref() != Some(hex::encode(Sha256::digest(&bytes)).as_str()) {
                    return Err("Cette version du jeu n'est pas encore prise en charge par le patch. Le jeu n'a pas été modifié.".into());
                }
                bytes
            }
        };
        let wrong = || format!("Le patch est abîmé ({}).", piece.f);
        let mut result = Vec::with_capacity(piece.n);
        let from = piece.ops.0 * 12;
        for copy in copies.get(from..from + piece.ops.1 * 12).ok_or_else(wrong)?.chunks_exact(12) {
            let field = |index: usize| u32::from_le_bytes(copy[index..index + 4].try_into().unwrap()) as usize;
            let (new, at, length) = (field(0) == 1, field(4), field(8));
            if result.len() + length > piece.n {
                return Err(wrong());
            }
            if new {
                let start = result.len();
                result.resize(start + length, 0);
                fresh.seek(SeekFrom::Start(at as u64)).and_then(|_| fresh.read_exact(&mut result[start..])).map_err(|_| wrong())?;
            } else {
                result.extend_from_slice(source.get(at..at + length).ok_or_else(wrong)?);
            }
        }
        if result.len() != piece.n || (!piece.sha256.is_empty() && hex::encode(Sha256::digest(&result)) != piece.sha256) {
            return Err(wrong());
        }
        let path = inside(target, &piece.f)?;
        fs::create_dir_all(path.parent().unwrap()).and_then(|()| fs::write(&path, &result)).map_err(|error| denied(&path, error))?;
        written.push(piece.f.clone());
    }
    drop(fresh);
    fs::remove_file(&fresh_path).map_err(text)?;
    Ok(written)
}

/// Moves a file, over the one there.
fn put(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| denied(to, error))?;
    }
    if to.exists() {
        fs::remove_file(to).map_err(|error| denied(to, error))?;
    }
    fs::rename(from, to).map_err(|error| denied(to, error))
}

/// Takes our files away and puts back those they had replaced; the folders left empty go too.
fn clear(folder: &Path, files: &[String]) -> Result<(), String> {
    for name in files {
        let (path, kept) = (inside(folder, name)?, inside(&folder.join(KEPT), name)?);
        if kept.is_file() {
            put(&kept, &path)?;
        } else if path.is_file() {
            fs::remove_file(&path).map_err(|error| denied(&path, error))?;
        }
        for (path, end) in [(path, folder.to_path_buf()), (kept, folder.to_path_buf())] {
            // Only a folder with nothing in it can be removed.
            path.ancestors().skip(1).take_while(|parent| *parent != end).all(|parent| fs::remove_dir(parent).is_ok() || !parent.exists());
        }
    }
    Ok(())
}

/// Lays the files of `work` in the game's folder, in place of the version there.
fn lay(folder: &Path, work: &Path, files: Vec<String>, release: &Release) -> Result<(), String> {
    let old = record(folder).unwrap_or_default();
    let known: std::collections::HashSet<&String> = old.fichiers.iter().collect();
    // Written down first: stopped half-way, all of them can still be taken away.
    let mut all = old.fichiers.clone();
    all.extend(files.iter().filter(|name| !known.contains(name)).cloned());
    keep(folder, &Record { fichiers: all, ..Default::default() })?;
    for name in &files {
        let path = inside(folder, name)?;
        if path.is_file() && !known.contains(name) {
            put(&path, &inside(&folder.join(KEPT), name)?)?;
        }
        put(&inside(work, name)?, &path)?;
    }
    let now: std::collections::HashSet<&String> = files.iter().collect();
    let gone: Vec<String> = old.fichiers.iter().filter(|name| !now.contains(name)).cloned().collect();
    clear(folder, &gone)?;
    keep(folder, &Record { tag: release.tag.clone(), version: release.version.clone(), fichiers: files })
}

pub fn install(project: &str, folder: &Path, release: &Release, progress: &Shared) -> Result<String, String> {
    let downloads = patch::data_dir().join(CHANNEL);
    let _ = fs::remove_dir_all(&downloads);
    fs::create_dir_all(&downloads).map_err(|error| error.to_string())?;
    progress.lock().unwrap().cancellable = true;
    let archive = downloads.join("remake.zip");
    let result = patch::download(&psp::asset(project, CHANNEL, release, &release.name), &archive, release.size, "patch Remake", progress).and_then(|()| {
        if !release.sha256.is_empty() && patch::sha256(&archive) != release.sha256 {
            return Err("Le patch téléchargé est abîmé : réessayez.".to_string());
        }
        apply(folder, &archive, release, progress)
    });
    let _ = fs::remove_dir_all(&downloads);
    result.map(|()| format!("Patch Remake {} installé.", release.date()))
}

fn apply(folder: &Path, archive: &Path, release: &Release, progress: &Shared) -> Result<(), String> {
    let work = folder.join(WORK);
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|error| denied(folder, error))?;
    let result = build(folder, archive, &work, progress).and_then(|files| {
        stopped(progress)?;
        progress.lock().unwrap().cancellable = false;
        lay(folder, &work, files, release)
    });
    let _ = fs::remove_dir_all(&work);
    result
}

pub fn uninstall(folder: &Path) -> Result<String, String> {
    let Some(record) = record(folder) else { return Err("Le patch n'est pas installé.".into()) };
    clear(folder, &record.fichiers)?;
    fs::remove_file(folder.join(RECORD)).map_err(|error| denied(folder, error))?;
    Ok("Patch retiré : le jeu est comme avant.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn release(tag: &str) -> Release {
        Release { tag: tag.into(), version: tag.trim_start_matches("remake-").into(), name: "x.zip".into(), size: 0, sha256: String::new(), test: false, warning: String::new(), discs: Vec::new() }
    }

    fn pac(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut names = Vec::new();
        let start = 16 + 32 * files.len();
        let at: Vec<usize> = files.iter().map(|(name, _)| { let at = start + names.len(); names.extend(name.bytes()); names.push(0); at }).collect();
        let mut out = b"FPAC".to_vec();
        out.extend((files.len() as u32).to_le_bytes());
        out.extend([0u8; 8]);
        let mut data = start + names.len();
        for ((_, bytes), name) in files.iter().zip(at) {
            for value in [0, name, bytes.len(), data] {
                out.extend((value as u64).to_le_bytes());
            }
            data += bytes.len();
        }
        out.extend(names);
        files.iter().for_each(|(_, bytes)| out.extend(*bytes));
        out
    }

    fn patch_zip(path: &Path, original: &[u8], name: &str) {
        let sha = |bytes: &[u8]| hex::encode(Sha256::digest(bytes));
        let plan = format!(
            r#"{{"jeu":"x","fichiers":[{{"f":"script_fr/{name}.dat","de":["script_fr.pac","script_fr/a.dat"],"sha0":"{}","n":8,"ops":[0,2],"sha256":"{}"}},{{"f":"asset_fr/b.dds","de":null,"sha0":null,"n":4,"ops":[2,1]}}]}}"#,
            sha(original),
            sha(b"hellNEUF")
        );
        let copies: Vec<u8> = [[0u32, 0, 4], [1, 0, 4], [1, 0, 4]].concat().iter().flat_map(|value| value.to_le_bytes()).collect();
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in [("remake.json", plan.as_bytes()), ("copies", &copies), ("nouveau", b"NEUF")] {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn installs_updates_and_gives_the_folder_back() {
        let root = std::env::temp_dir().join(format!("ln-remake-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let game = root.join("jeu");
        fs::create_dir_all(game.join("pac/steam")).unwrap();
        fs::create_dir_all(game.join("asset_fr")).unwrap();
        fs::write(game.join("pac/steam/script_fr.pac"), pac(&[("script_fr/z.dat", b"zz"), ("script_fr/a.dat", b"hello")])).unwrap();
        // Another mod's file.
        fs::write(game.join("asset_fr/b.dds"), b"mod").unwrap();
        let zip = root.join("p.zip");
        patch_zip(&zip, b"hello", "a");
        apply(&game, &zip, &release("remake-1"), &Shared::default()).unwrap();
        assert_eq!(fs::read(game.join("script_fr/a.dat")).unwrap(), b"hellNEUF");
        assert_eq!(fs::read(game.join("asset_fr/b.dds")).unwrap(), b"NEUF");
        assert_eq!(installed(&game), Some(("remake-1".into(), "1".into())));
        // The next version no longer has a.dat; the mod's file is still the one kept.
        patch_zip(&zip, b"hello", "c");
        apply(&game, &zip, &release("remake-2"), &Shared::default()).unwrap();
        assert!(!game.join("script_fr/a.dat").exists() && game.join("script_fr/c.dat").exists());
        // An unknown version of the game: nothing changes.
        patch_zip(&zip, b"other", "d");
        assert!(apply(&game, &zip, &release("remake-3"), &Shared::default()).unwrap_err().contains("version du jeu"));
        assert_eq!(installed(&game).unwrap().0, "remake-2");
        uninstall(&game).unwrap();
        assert_eq!(fs::read(game.join("asset_fr/b.dds")).unwrap(), b"mod");
        let left: Vec<String> = fs::read_dir(&game).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(inside(&game, "../x").is_err() && inside(&game, "/x").is_err() && inside(&game, "a:b").is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    /// The real archives and patch: REMAKE_JEU (read only: its pac folder), REMAKE_ZIP, files written under REMAKE_OUT.
    #[test]
    #[ignore]
    fn builds_the_real_patch() {
        let path = |name: &str| PathBuf::from(std::env::var_os(name).unwrap());
        let out = path("REMAKE_OUT");
        fs::create_dir_all(&out).unwrap();
        println!("{} fichiers", build(&path("REMAKE_JEU"), &path("REMAKE_ZIP"), &out, &Shared::default()).unwrap().len());
    }
}
