//! A patch announced for a given time (the catalogue's "release_at"): until then the project's big
//! picture is blurred under a countdown, on the home and on its page, and its button is greyed.
//! Whoever is already offered a version (testers) installs it as usual. The countdown ends at its
//! time, or as soon as the platform serves a public release.

use crate::app::App;
use crate::catalog::Project;
use crate::motion::{self, alpha, clamp01, ease_out_quint};
use crate::patch::Installed;
use crate::theme::Theme;
use eframe::egui::{self, Align2, Rect, Vec2, pos2, vec2};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Seconds between two questions to the platform once the time has come, and how long they go on.
const RETRY: f64 = 30.0;
const RETRY_FOR: f64 = 86_400.0;

/// When a patch comes out.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Moment {
    /// Seconds since 1970 (UTC).
    pub at: i64,
}

impl Moment {
    /// "2026-12-18T18:00:00+01:00"; None when it is anything else.
    pub fn parse(text: &str) -> Option<Moment> {
        let number = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
        let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
        let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
        let offset = match text.get(19..)? {
            "Z" => 0,
            zone => {
                let sign = match zone.get(0..1)? {
                    "+" => 1,
                    "-" => -1,
                    _ => return None,
                };
                sign * (number(20, 22)? * 3600 + number(23, 25)? * 60)
            }
        };
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        // Days since 1970 of a date of the Gregorian calendar, the year counted from March.
        let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
        let era = y.div_euclid(400);
        let of_era = y.rem_euclid(400);
        let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + (153 * m + 2) / 5 + day - 1 - 719_468;
        Some(Moment { at: days * 86_400 + hour * 3600 + minute * 60 + second - offset })
    }

    /// Seconds left (negative once it is past).
    fn left(&self) -> f64 {
        self.at as f64 - SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_secs_f64()).unwrap_or(0.0)
    }
}

impl App {
    /// The seconds left before a project's patch, while it is awaited.
    pub fn countdown(&self, project: &Project) -> Option<f64> {
        let left = project.game?.release_at?.left();
        (left > 0.0 && !self.released(project)).then_some(left)
    }

    /// Awaited, and nothing to install or play meanwhile: its button is greyed.
    pub fn awaited(&self, project: &Project) -> bool {
        if self.countdown(project).is_none() {
            return false;
        }
        let offered = matches!(self.release(project), Some(Ok(Some(_))));
        let installed = self.state(project).is_some_and(|state| matches!(state.installed, Installed::Version(_)) || state.interrupted);
        !offered && !installed
    }

    fn released(&self, project: &Project) -> bool {
        matches!(self.offered(project), Some(Ok(offers)) if offers.releases.iter().any(|release| release.channel == "release"))
    }

    /// A window left open when the time comes asks the platform until the release is there.
    pub fn ask_awaited(&mut self, context: &egui::Context) {
        for project in &self.catalog.projects {
            let Some(game) = project.game else { continue };
            let Some(left) = game.release_at.map(|moment| moment.left()) else { continue };
            if left > 0.0 || left < -RETRY_FOR || self.released(project) {
                continue;
            }
            context.request_repaint_after(Duration::from_secs_f64(RETRY));
            if self.now - self.awaited_asked < RETRY {
                return;
            }
            self.awaited_asked = self.now;
            let Some(slot) = self.offers.get(&project.id).cloned() else { return };
            let (token, context) = (self.access.session.as_ref().map(|session| session.token.clone()), context.clone());
            std::thread::spawn(move || {
                // A failed question leaves what is known.
                if let Ok(offers) = crate::patch::offers(game.project, token.as_deref()) {
                    *slot.lock().unwrap() = Some(Ok(offers));
                    context.request_repaint();
                }
            });
            return;
        }
    }

    /// The countdown, as big as `room` lets it, in its middle: 8:09:51:30, the last day 09:51:30.
    pub fn draw_countdown(&mut self, painter: &egui::Painter, room: Rect, theme: &Theme, left: f64, opacity: f32) {
        let shown = left.ceil() as i64;
        let since = (shown as f64 - left) as f32;
        let figures = |seconds: i64| {
            let clock = format!("{:02}:{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
            if shown >= 86_400 { format!("{}:{clock}", seconds / 86_400) } else { clock }
        };
        let (new, old) = (figures(shown), figures(shown + 1));
        // Every figure in a cell of the same width: nothing shifts as they change.
        let measure = |size: f32| {
            let font = motion::display(size);
            let cell = ('0'..='9').map(|digit| motion::width(painter, &digit.to_string(), &font)).fold(0.0, f32::max) * 1.04;
            (cell, motion::width(painter, ":", &font) * 1.9)
        };
        let total = |(cell, colon): (f32, f32)| new.chars().map(|c| if c == ':' { colon } else { cell }).sum::<f32>();
        let size = (100.0 * room.width() / total(measure(100.0))).min(room.height() / 1.2).min(176.0);
        if size < 12.0 {
            return;
        }
        let (cell, colon) = measure(size);
        let font = motion::display(size);
        let turn = if self.reduced { 1.0 } else { ease_out_quint(clamp01(since / 0.35)) };
        if turn < 1.0 {
            self.moving = true;
        }
        // The font's figures sit above the middle of their line.
        let middle = room.center().y + size * 0.085;
        let mut x = room.center().x - total((cell, colon)) / 2.0;
        let mut spots = Vec::new();
        for (index, c) in new.chars().enumerate() {
            let width = if c == ':' { colon } else { cell };
            let at = pos2(x + width / 2.0, middle);
            x += width;
            match old.chars().nth(index).filter(|gone| old.len() == new.len() && *gone != c && turn < 1.0) {
                // The old figure drops out, the new one comes from above.
                Some(gone) => {
                    spots.push((at + vec2(0.0, turn * size * 0.45), gone, 1.0 - turn));
                    spots.push((at - vec2(0.0, (1.0 - turn) * size * 0.45), c, turn));
                }
                None => spots.push((at, c, 1.0)),
            }
        }
        // All the shadows first: none falls on a neighbour.
        for (offset, colour) in [(size * 0.055, theme.accent2), (0.0, theme.accent)] {
            for (at, c, strength) in &spots {
                painter.text(*at + Vec2::splat(offset), Align2::CENTER_CENTER, c, font.clone(), alpha(colour, opacity * strength));
            }
        }
        painter.ctx().request_repaint_after(Duration::from_secs_f32((1.0 - since).max(0.01)));
    }
}

#[cfg(test)]
mod tests {
    use super::Moment;

    #[test]
    fn reads_the_catalogue_s_time() {
        let moment = Moment::parse("2026-12-18T18:00:00+01:00").unwrap();
        assert_eq!(moment.at, 1_797_613_200);
        assert_eq!(Moment::parse("2024-02-29T00:30:00Z").unwrap().at, 1_709_166_600);
        assert_eq!(Moment::parse("2026-12-18"), None);
        assert_eq!(Moment::parse(""), None);
    }
}
