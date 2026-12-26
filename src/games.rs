//! The games the installer patches, and their presentation (description,
//! languages, credits) given by the site's catalogue (api/launcher.php).

use serde_json::Value;

/// A game the installer knows how to patch: the platform project that
/// publishes its patch and how to find it on disk. The site's catalogue lists
/// them (api/launcher.php "games", app/InstallerGames.php): a new game needs
/// no new installer.
#[derive(PartialEq)]
pub struct Game {
    /// Platform project (plateforme/api/patch.php?project=…).
    pub project: &'static str,
    /// The catalogue's id of its page; None when it has none yet (the 3rd):
    /// it is shown from its name, after the game `after`.
    pub catalogue: Option<&'static str>,
    pub after: Option<&'static str>,
    /// Its name (dialogs).
    pub name: &'static str,
    pub steam_id: u32,
    pub gog_id: u64,
    /// Folder name under steamapps/common.
    pub steam_folder: &'static str,
    /// The executable the "Jouer" button starts outside Steam.
    pub exe: &'static str,
    /// A file that proves a folder is this game.
    pub marker: &'static str,
    /// Leftovers of the old patch (DLL that translated at launch and its
    /// data_fr folder): moved to "ancien_patch" before installing.
    pub old_patch: &'static [&'static str],
    /// Its Japanese voices (SoraVoice: dsound.dll + voice/) can be installed:
    /// the platform serves them when the project's "voix" release exists.
    pub voices: bool,
    /// The discs its PSP version is made from ("ULES-01556"), patched on the player's ISO (psp.rs). Empty: no PSP version.
    pub psp_disc: &'static str,
    /// Its remake, another game on the disk with its own patch (remake.rs).
    pub remake: Option<&'static Game>,
    /// When its patch comes out, while it is announced (countdown.rs).
    pub release_at: Option<crate::countdown::Moment>,
}

/// Every game read so far, one per project: a game lives as long as the
/// installer (a handful, read again only when the site changes one).
fn registry() -> &'static std::sync::Mutex<Vec<&'static Game>> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<Vec<&'static Game>>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn leak(text: &str) -> &'static str {
    Box::leak(text.to_string().into_boxed_str())
}

/// One game of the catalogue; `project` when it is another version of that project's game.
fn read(item: &Value, project: Option<&str>) -> Option<Game> {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let project = project.map(str::to_string).unwrap_or_else(|| text("project"));
    let exe = text("exe");
    if project.is_empty() || exe.is_empty() {
        return None;
    }
    let optional = |key: &str| Some(text(key)).filter(|value| !value.is_empty());
    let old_patch: Vec<String> = item
        .get("old_patch")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    Some(Game {
        project: leak(&project),
        catalogue: optional("catalogue").map(|value| leak(&value)),
        after: optional("after").map(|value| leak(&value)),
        name: leak(&text("name")),
        steam_id: item.get("steam_id").and_then(Value::as_u64).unwrap_or(0) as u32,
        gog_id: item.get("gog_id").and_then(Value::as_u64).unwrap_or(0),
        steam_folder: leak(&text("steam_folder")),
        marker: leak(&optional("marker").unwrap_or_else(|| exe.clone())),
        exe: leak(&exe),
        old_patch: Box::leak(old_patch.iter().map(|file| leak(file)).collect::<Vec<_>>().into_boxed_slice()),
        voices: item.get("voices").and_then(Value::as_bool).unwrap_or(false),
        psp_disc: leak(&text("psp_disc")),
        remake: item.get("remake").and_then(|remake| read(remake, Some(&project))).map(|remake| &*Box::leak(Box::new(remake))),
        release_at: crate::countdown::Moment::parse(&text("release_at")),
    })
}

/// The games of a catalogue (its "games"), in its order.
pub fn from_catalogue(launcher: &Value) -> Vec<&'static Game> {
    let mut games = Vec::new();
    for item in launcher.get("games").and_then(Value::as_array).into_iter().flatten() {
        let Some(candidate) = read(item, None) else { continue };
        let mut known = registry().lock().unwrap();
        let game = match known.iter().position(|game| game.project == candidate.project) {
            Some(index) if *known[index] == candidate => known[index],
            Some(index) => {
                known[index] = Box::leak(Box::new(candidate));
                known[index]
            }
            None => {
                let game: &'static Game = Box::leak(Box::new(candidate));
                known.push(game);
                game
            }
        };
        games.push(game);
    }
    games
}

/// What the site's project page says of a game (api/launcher.php).
#[derive(Clone, Default)]
pub struct Sheet {
    pub description: String,
    pub warning: String,
    pub languages: String,
    pub credits: Vec<Credit>,
}

#[derive(Clone)]
pub enum Credit {
    /// A team ("Traduction"), with the colour the site gives it.
    Team(String, [u8; 3]),
    Person(String),
}

/// The sheet of one project of the catalogue: its description, languages, warning, and its
/// credits as teams ({team, colour "#RRGGBB", people}) laid out one after the other.
pub fn sheet(item: &Value) -> Sheet {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let mut credits = Vec::new();
    for team in item.get("credits").and_then(Value::as_array).into_iter().flatten() {
        let name = team.get("team").and_then(Value::as_str).unwrap_or_default().trim();
        if !name.is_empty() {
            let colour = team
                .get("colour")
                .and_then(Value::as_str)
                .and_then(|hex| u32::from_str_radix(hex.trim_start_matches('#'), 16).ok())
                .map(|value| [(value >> 16) as u8, (value >> 8) as u8, value as u8])
                .unwrap_or([0x46, 0x33, 0x20]);
            credits.push(Credit::Team(name.to_string(), colour));
        }
        for person in team.get("people").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            credits.push(Credit::Person(person.to_string()));
        }
    }
    Sheet { description: text("description"), warning: strip_tags(&text("warning")), languages: text("languages"), credits }
}

pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(c),
            _ => {}
        }
    }
    out.replace("&nbsp;", " ").replace("&amp;", "&")
}
