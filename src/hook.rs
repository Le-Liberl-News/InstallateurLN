//! The patch's hook: the dinput8.dll of LiberlNewsPatch, shipped in the release
//! kit ("kit" of patch.json). At launch it updates the patch from the channel the
//! player chose here (liberln.json), shows the Discord status and offers a review
//! at the end of the story. Under Linux, Proton is told to load it.
//!
//! A dinput8.dll that is not the hook (the testers' overlay, another mod) is left
//! in place: the patch works without the hook.

use crate::games::Game;
use crate::patch::{Manifest, Source};
use std::fs;
use std::path::Path;

const DLL: &str = "dinput8.dll";
/// An export only the hook has (its review window).
const SIGNATURE: &[u8] = b"LiberlNewsReviewW";

fn contains(path: &Path, text: &[u8]) -> bool {
    fs::read(path).map(|bytes| bytes.windows(text.len()).any(|window| window == text)).unwrap_or(false)
}

pub fn is_hook(path: &Path) -> bool {
    contains(path, SIGNATURE)
}

/// SoraVoice's dinput8.dll: a second loader of voice/ed_voice.dll. With its
/// dsound.dll there, the voices load without it.
fn replaceable_voice_loader(folder: &Path) -> bool {
    folder.join("dsound.dll").is_file() && contains(&folder.join(DLL), b"voice/ed_voice.dll")
}

/// After an installation: the channel noted for the hook, the hook copied. The
/// text added to the installer's message ("" when all went well).
pub fn install(game: &Game, folder: &Path, source: &Source, manifest: &Manifest) -> String {
    if let Source::Platform { project, channel, tag, .. } = source {
        let state = serde_json::json!({
            "project": project, "channel": channel, "tag": tag.clone().unwrap_or_default(), "version": manifest.version,
        });
        let _ = fs::write(folder.join("liberln.json"), format!("{}\n", serde_json::to_string_pretty(&state).unwrap_or_default()));
    }
    if !manifest.kit.iter().any(|name| name == DLL) {
        return String::new();
    }
    let target = folder.join(DLL);
    if target.is_file() && !is_hook(&target) && !replaceable_voice_loader(folder) {
        return " Un autre dinput8.dll est déjà dans le dossier du jeu : il est gardé.".into();
    }
    let bytes = match source {
        Source::Folder(dir) => fs::read(dir.join(DLL)).map_err(|error| error.to_string()),
        Source::Platform { .. } => download(&source.asset_url(DLL), source.token()),
    };
    let bytes = match bytes {
        Ok(bytes) if bytes.windows(SIGNATURE.len()).any(|window| window == SIGNATURE) => bytes,
        Ok(_) => return " Mise à jour automatique indisponible (fichier inattendu).".into(),
        Err(error) => return format!(" Mise à jour automatique indisponible ({error})."),
    };
    let temporary = folder.join("dinput8.dll.tmp");
    if let Err(error) = fs::write(&temporary, &bytes).and_then(|_| fs::rename(&temporary, &target)) {
        let _ = fs::remove_file(&temporary);
        return format!(" Mise à jour automatique indisponible ({error}).");
    }
    #[cfg(not(windows))]
    match crate::voices::proton_override(game, "dinput8") {
        Ok(true) => {}
        Ok(false) => return " Lancez le jeu une fois depuis Steam, puis réinstallez le patch pour activer sa mise à jour automatique.".into(),
        Err(_) => return " Pour la mise à jour automatique, ajoutez WINEDLLOVERRIDES=\"dinput8=n,b\" %command% aux options de lancement du jeu.".into(),
    }
    #[cfg(windows)]
    let _ = game;
    String::new()
}

/// Back to English: the hook and its note go too (never another dinput8.dll).
pub fn uninstall(folder: &Path) {
    let _ = fs::remove_file(folder.join("liberln.json"));
    let target = folder.join(DLL);
    if is_hook(&target) {
        let _ = fs::remove_file(target);
    }
}

fn download(url: &str, token: Option<&str>) -> Result<Vec<u8>, String> {
    let mut request = ureq::get(url).header("User-Agent", "InstallateurLiberlNews");
    if let Some(token) = token {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    let response = request.call().map_err(|error| error.to_string())?;
    response.into_body().with_config().limit(16 << 20).read_to_vec().map_err(|error| error.to_string())
}
