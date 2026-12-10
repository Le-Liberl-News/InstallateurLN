use crate::patch;
use std::io::{Read, Write};

#[test]
fn interrupted_transfer_resumes_and_handles_servers_ignoring_ranges() {
    for ignore_range in [false, true] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let payload = vec![b'x'; 262144];
        let expected = payload.clone();
        let server = std::thread::spawn(move || {
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut headers=Vec::new();
                while !headers.ends_with(b"\r\n\r\n") { let mut byte=[0];stream.read_exact(&mut byte).unwrap();headers.push(byte[0]); }
                let headers=String::from_utf8(headers).unwrap().to_lowercase();
                if attempt==0 {
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"fixture\"\r\nConnection: close\r\n\r\n",payload.len()).unwrap();
                    stream.write_all(&payload[..131072]).unwrap();
                } else {
                    let range=headers.lines().find_map(|line|line.strip_prefix("range: bytes=")).expect("retry requests the missing bytes");
                    let start:usize=range.trim_end_matches('-').parse().unwrap();
                    assert!(start>0 && start<payload.len());
                    if ignore_range {
                        write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",payload.len()).unwrap();
                        stream.write_all(&payload).unwrap();
                    } else {
                        assert!(headers.contains("if-range: \"fixture\""));
                        write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",payload.len()-start,start,payload.len()-1,payload.len()).unwrap();
                        stream.write_all(&payload[start..]).unwrap();
                    }
                }
            }
        });
        let folder=std::env::temp_dir().join(format!("ln-download-{}-{}",std::process::id(),address.port()));
        std::fs::create_dir_all(&folder).unwrap();
        let target=folder.join("archive.zip");
        let result=patch::download(&format!("http://{address}/archive"),&target,expected.len() as u64,"fixture",&Default::default());
        server.join().unwrap();
        result.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(),expected);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[test]
fn unrecognised_game_files_are_named_before_anything_is_downloaded() {
    let folder = std::env::temp_dir().join(format!("ln-unknown-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let kit = folder.join("kit");
    std::fs::create_dir_all(&kit).unwrap();
    std::fs::write(folder.join("ed6_win.exe"), b"another store's exe").unwrap();
    std::fs::write(folder.join("ED6_DT01.dat"), b"steam").unwrap();
    let steam = patch::sha256(&folder.join("ED6_DT01.dat"));
    let manifest = format!(
        r#"{{"version":"test","files":[{{"file":"ed6_win.exe","original_sha256":"{0}0","patched_sha256":"{0}1","delta":"missing-a.vcdiff"}},{{"file":"ED6_DT01.dat","original_sha256":"{steam}","patched_sha256":"{0}2","delta":"missing-b.vcdiff"}}]}}"#,
        "f".repeat(63)
    );
    std::fs::write(kit.join("patch.json"), manifest).unwrap();
    let game = fc_game();
    let error = patch::install(game, &folder, &patch::Source::Folder(kit), &Default::default()).unwrap_err();
    assert!(error.starts_with("Version du jeu non prise en charge"), "{error}");
    assert!(error.contains("• ed6_win.exe") && !error.contains("ED6_DT01.dat"), "{error}");
    assert_eq!(std::fs::read(folder.join("ed6_win.exe")).unwrap(), b"another store's exe");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn the_version_of_the_players_game_is_picked_among_the_variants() {
    let folder = std::env::temp_dir().join(format!("ln-variant-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let kit = folder.join("kit");
    std::fs::create_dir_all(kit.join("deltas")).unwrap();
    let xdelta = patch::xdelta3().unwrap();
    let make = |name: &str, english: &[u8], french: &[u8]| {
        let (source, target) = (folder.join(format!("{name}.en")), folder.join(format!("{name}.fr")));
        std::fs::write(&source, english).unwrap();
        std::fs::write(&target, french).unwrap();
        let delta = kit.join("deltas").join(format!("{name}.xdelta"));
        let status = std::process::Command::new(&xdelta).arg("-e").arg("-f").arg("-s").arg(&source).arg(&target).arg(&delta).status().unwrap();
        assert!(status.success());
        (patch::sha256(&source), patch::sha256(&target))
    };
    let (steam, steam_fr) = make("steam", b"steam exe, september 2022", b"exe steam, septembre 2022");
    let (old, old_fr) = make("old", b"older exe, july 2021", b"ancien exe, juillet 2021");
    std::fs::write(folder.join("ed6_win.exe"), b"older exe, july 2021").unwrap();
    let manifest = format!(
        r#"{{"version":"test","files":[{{"file":"ed6_win.exe","original_sha256":"{steam}","patched_sha256":"{steam_fr}","delta":"deltas/steam.xdelta","variants":[{{"version":"2021-07","original_sha256":"{old}","patched_sha256":"{old_fr}","delta":"deltas/old.xdelta"}}]}}]}}"#
    );
    std::fs::write(kit.join("patch.json"), manifest).unwrap();
    let game = fc_game();
    let source = patch::Source::Folder(kit);
    patch::install(game, &folder, &source, &Default::default()).unwrap();
    assert_eq!(std::fs::read(folder.join("ed6_win.exe")).unwrap(), b"ancien exe, juillet 2021");
    assert_eq!(std::fs::read(folder.join("dat_en").join("ed6_win.exe")).unwrap(), b"older exe, july 2021");
    // Installed again: already this version's French file.
    patch::install(game, &folder, &source, &Default::default()).unwrap();
    assert_eq!(std::fs::read(folder.join("ed6_win.exe")).unwrap(), b"ancien exe, juillet 2021");
    let _ = std::fs::remove_dir_all(&folder);
}


/// FC as the site's catalogue describes it (api/launcher.php "games").
fn fc_game() -> &'static crate::games::Game {
    let launcher = serde_json::json!({"games": [{
        "catalogue": "sky-fc", "project": "sky-fc", "name": "Trails in the Sky FC", "steam_id": 251150,
        "gog_id": 1207665083u64, "steam_folder": "Trails in the Sky FC", "exe": "ed6_win_DX9.exe",
        "marker": "ED6_DT01.dir", "old_patch": ["dinput8.dll", "data_fr", "icudt71.dll", "icuuc71.dll"], "voices": true
    }]});
    crate::games::from_catalogue(&launcher)[0]
}

/// Zero's whole test kit on a copy of its English files (LN_ZERO_GAME, LN_ZERO_KIT, LN_ZERO_COPY): how long installing takes.
#[test]
#[ignore]
fn zero_kit_installs_on_a_copy() {
    let (Ok(game_dir), Ok(kit), Ok(copy)) = (std::env::var("LN_ZERO_GAME"), std::env::var("LN_ZERO_KIT"), std::env::var("LN_ZERO_COPY")) else { return };
    let copy = std::path::PathBuf::from(copy);
    for part in ["data/scena_us", "data/text_us", "data/battle_us/dat", "data/system_us/fontdat"] {
        let from = std::path::Path::new(&game_dir).join(part);
        let to = copy.join(part);
        std::fs::create_dir_all(&to).unwrap();
        for entry in std::fs::read_dir(&from).unwrap().flatten() {
            if entry.path().is_file() {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }
    std::fs::write(copy.join("zero.exe"), b"").unwrap();
    let launcher = serde_json::json!({"games": [{"catalogue": "zero", "project": "trails-zero", "name": "Trails from Zero",
        "steam_id": 1668510, "steam_folder": "Trails from Zero", "exe": "zero.exe", "marker": "zero.exe"}]});
    let game = crate::games::from_catalogue(&launcher)[0];
    let started = std::time::Instant::now();
    let result = patch::install(game, &copy, &patch::Source::Folder(std::path::PathBuf::from(kit)), &Default::default());
    eprintln!("installation : {:?} en {:.1} s", result.as_ref().map(|_| "ok"), started.elapsed().as_secs_f64());
    assert!(result.is_ok(), "{result:?}");
}

/// The version the platform offers this computer's account, installed on a copy of the game in English
/// (LN_KIT_PROJECT: sky-sc; LN_KIT_COPY: the copy), then removed: the hook (hook.rs) comes and goes with it.
#[test]
#[ignore]
fn offered_version_installs_its_hook_on_a_copy() {
    let (Ok(project), Ok(copy)) = (std::env::var("LN_KIT_PROJECT"), std::env::var("LN_KIT_COPY")) else { return };
    let copy = std::path::PathBuf::from(copy);
    let catalogue = crate::catalog::bundled();
    let game = *catalogue.games.iter().find(|game| game.project == project).expect("a game of the catalogue");
    let token = crate::access::Access::remembered().session.map(|session| session.token);
    let offers = patch::offers(&project, token.as_deref()).expect("offers");
    let release = offers.pick(None).expect("a version offered").clone();
    let source = patch::Source::for_game(game).chosen(&release, if release.private { token } else { None });
    let result = patch::install(game, &copy, &source, &Default::default());
    eprintln!("{} ({}) : {result:?}", release.tag, release.channel);
    assert!(result.is_ok());
    assert!(crate::hook::is_hook(&copy.join("dinput8.dll")));
    let note: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(copy.join("liberln.json")).unwrap()).unwrap();
    assert_eq!((note["channel"].as_str(), note["tag"].as_str()), (Some(release.channel.as_str()), Some(release.tag.as_str())));
    if std::env::var("LN_KIT_KEEP").is_ok() {
        return;
    }
    patch::uninstall(&copy, &Default::default()).unwrap();
    assert!(!copy.join("dinput8.dll").exists() && !copy.join("liberln.json").exists() && !copy.join("version.txt").exists());
}
