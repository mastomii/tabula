// Engine marks: the product logo where one is bundled (SVGs from techicons.dev,
// tech-stack-icons.com and the vendors' own sites in assets/db), otherwise a two-letter monogram in the engine's colour.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use egui::{Align2, Color32, ImageSource, Rect, Stroke, Ui};

use crate::driver::Driver;
use crate::theme::{self, Palette};

/// Logo file name and, for dark tiles, colour swaps that lift near-black parts of the
/// artwork so it stays visible (the original colours are kept on light tiles).
fn logo_file(driver: Driver) -> Option<(&'static str, &'static [u8], &'static [(&'static str, &'static str)])> {
    macro_rules! svg {
        ($name:literal, $swaps:expr) => {
            Some(($name, include_bytes!(concat!("../assets/db/", $name, ".svg")).as_slice(), $swaps))
        };
    }
    match driver {
        Driver::Postgres => svg!("postgresql", &[]),
        Driver::MySql => svg!("mysql", &[("#00618A", "#5BAFD3")]),
        Driver::Sqlite => svg!("sqlite", &[("#003956", "#6FB3DC")]),
        // Drawn without any fill, i.e. black.
        Driver::SqlServer => svg!("microsoftsqlserver", &[("<svg ", "<svg fill=\"#D9D9DE\" ")]),
        Driver::MongoDb => svg!("mongodb", &[]),
        Driver::Redis => svg!("redis", &[]),
        Driver::Cassandra => svg!("cassandra", &[("#353333", "#D9D9DE")]),
        Driver::Elasticsearch => svg!("elasticsearch", &[("#343741", "#D9D9DE")]),
        Driver::InfluxDb => svg!("influxdb", &[("#020a47", "#A5A6FF")]),
        Driver::MariaDb => svg!("mariadb", &[("#1f305f", "#8FA9E0")]),
        // Black bars on light tiles, the brand yellow on dark ones.
        Driver::ClickHouse => svg!("clickhouse", &[("#161616", "#faff69")]),
        // Swap the black disc and the yellow mark, as DuckDB does on dark backgrounds.
        Driver::DuckDb => svg!("duckdb", &[("#000", "#tmp"), ("#fff100", "#000"), ("#tmp", "#fff100")]),
        Driver::DynamoDb => svg!("dynamodb", &[]),
        // Google Cloud's product icon (cloud.google.com/icons).
        Driver::BigQuery => svg!("bigquery", &[]),
        // The mark from cockroachlabs.com: ink on light tiles, the brand lime on dark ones.
        Driver::Cockroach => svg!("cockroachdb", &[("#151515", "#AEDE54")]),
        // libSQL is Turso's fork of SQLite.
        Driver::LibSql => svg!("turso", &[]),
        _ => None,
    }
}

fn logo(driver: Driver, dark: bool) -> Option<ImageSource<'static>> {
    let (name, bytes, swaps) = logo_file(driver)?;
    if !dark || swaps.is_empty() {
        return Some(ImageSource::Bytes { uri: format!("bytes://db/{}.svg", name).into(), bytes: bytes.into() });
    }
    // Built once per engine and kept for the life of the process.
    static DARK: OnceLock<Mutex<HashMap<&'static str, &'static [u8]>>> = OnceLock::new();
    let mut cache = DARK.get_or_init(Default::default).lock().ok()?;
    let dark_bytes = *cache.entry(name).or_insert_with(|| {
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        for (from, to) in swaps {
            text = text.replace(from, to);
        }
        Box::leak(text.into_bytes().into_boxed_slice())
    });
    Some(ImageSource::Bytes { uri: format!("bytes://db/{}-dark.svg", name).into(), bytes: dark_bytes.into() })
}

/// The engine's colour, adjusted to stay readable on the tile of the current theme.
pub fn color(pal: &Palette, driver: Driver) -> Color32 {
    let [_, r, g, b] = driver.color().to_be_bytes();
    let c = Color32::from_rgb(r, g, b);
    let luma = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0;
    match (pal.dark, luma) {
        (true, l) if l < 0.5 => lerp(c, Color32::WHITE, 0.35),
        (false, l) if l > 0.55 => lerp(c, Color32::BLACK, 0.4),
        _ => c,
    }
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Paint the mark for `driver` filling `rect` (a square): a rounded tile in the theme's
/// surface colour with the logo or the monogram centred in it.
pub fn paint(ui: &Ui, pal: &Palette, driver: Driver, rect: Rect) {
    let side = rect.width().min(rect.height());
    let rounding = (side * 0.26).round();
    let (fill, border) = if pal.dark { (pal.active, pal.border_hi) } else { (Color32::WHITE, pal.border_hi) };
    ui.painter().rect(rect, rounding, fill, Stroke::new(1.0_f32, border));
    match logo(driver, pal.dark) {
        Some(src) => {
            egui::Image::new(src).paint_at(ui, rect.shrink((side * 0.16).round()));
        }
        None => {
            let font = theme::semibold((side * 0.44).round());
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, driver.monogram(), font, color(pal, driver));
        }
    }
}

/// Allocate a square of `size` points and paint the mark in it.
pub fn mark(ui: &mut Ui, pal: &Palette, driver: Driver, size: f32) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    paint(ui, pal, driver, rect);
    r
}
