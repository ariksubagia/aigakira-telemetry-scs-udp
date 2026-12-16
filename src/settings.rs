#![forbid(unsafe_code)]
//! The plugin's settings file, `aigakira_telemetry.toml`, next to the plugin
//! in the game's `bin/<platform>/plugins/` folder.
//!
//! Created with comments and defaults on the first start.

use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use toml_edit::{Array, DocumentMut, Item};

pub const FILE_NAME: &str = "aigakira_telemetry.toml";

#[derive(Clone, Debug, PartialEq)]
pub struct UdpSettings {
    pub enabled: bool,
    /// `host:port` receivers; joined with `,` for [`crate::config::Config`].
    pub targets: Vec<String>,
    pub hz: u32,
}

impl Default for UdpSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            // 45454: Touch Portal / general listeners; 45455: aigakira-trukari-overlay; 45457: aigakira-scs-map; 45458: aigakira-touchme.
            targets: vec![
                "127.0.0.1:45454".into(),
                "127.0.0.1:45455".into(),
                "127.0.0.1:45457".into(),
                "127.0.0.1:45458".into(),
            ],
            hz: 30,
        }
    }
}

/// Speed ceilings for the overspeed counters. Display and tracking only; the
/// plugin never limits anything.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackingSettings {
    /// Connect to the Trukari daemon on this PC.
    pub trukari: bool,
    pub ceiling_ets2_kmh: f64,
    pub ceiling_ats_mph: f64,
    /// Shorter stretches above the ceiling are not counted.
    pub grace_s: f64,
}

impl Default for TrackingSettings {
    fn default() -> Self {
        Self { trukari: true, ceiling_ets2_kmh: 100.0, ceiling_ats_mph: 70.0, grace_s: 10.0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub udp: UdpSettings,
    pub tracking: TrackingSettings,
}

pub struct Loaded {
    pub settings: Settings,
    pub path: Option<PathBuf>,
    /// The file did not exist and was written with defaults.
    pub created: bool,
    pub warnings: Vec<String>,
}

/// `<folder of the game executable>/plugins/aigakira_telemetry.toml`, i.e.
/// next to this plugin (`bin/win_x64/plugins/` or `bin/linux_x64/plugins/`).
pub fn default_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join("plugins").join(FILE_NAME))
}

pub fn template() -> String {
    let d = Settings::default();
    format!(
        r#"# aigakira-trukari-telemetry settings
# Created automatically on the first start. Edit and save, then restart the
# game for changes to take effect.

[udp]
# Stream telemetry as JSON over UDP (for Touch Portal, aigakira-trukari-overlay,
# or tools/udp_listen.py).
enabled = {udp_enabled}

# Receivers as "host:port". The AIGAKIRA_UDP_TARGET environment variable
# (comma-separated) overrides this.
# Defaults: 45454 (Touch Portal / listeners), 45455 (aigakira-trukari-overlay), 45457 (aigakira-scs-map), 45458 (aigakira-touchme).
targets = {targets}

# Datagrams per second, 1 to 120. AIGAKIRA_UDP_HZ overrides this.
hz = {hz}

[tracking]
# Send jobs to the Trukari app if it runs on this PC (docs/tracking-channel.md).
trukari = {trukari}

# Speed ceilings for the overspeed counters ("over" in the datagram). While
# Trukari is connected, its values are used instead.
ceiling_ets2_kmh = {ets2:?}
ceiling_ats_mph = {ats:?}
# Seconds above the ceiling that are ignored each time.
grace_s = {grace:?}
"#,
        udp_enabled = d.udp.enabled,
        targets = string_array(&d.udp.targets),
        hz = d.udp.hz,
        trukari = d.tracking.trukari,
        ets2 = d.tracking.ceiling_ets2_kmh,
        ats = d.tracking.ceiling_ats_mph,
        grace = d.tracking.grace_s,
    )
}

fn string_array(items: &[String]) -> Array {
    items.iter().map(String::as_str).collect()
}

/// Loads the file, creating it from [`template`] if it does not exist.
/// Never fails: problems become warnings and defaults are used.
pub fn load_or_create(path: Option<PathBuf>) -> Loaded {
    let mut warnings = Vec::new();
    let Some(path) = path else {
        warnings.push("cannot determine the plugin folder; using default settings".into());
        return Loaded { settings: Settings::default(), path: None, created: false, warnings };
    };
    let mut created = false;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let t = template();
            match write_atomic(&path, &t) {
                Ok(()) => created = true,
                Err(e) => warnings.push(format!("cannot create {}: {e}", path.display())),
            }
            t
        }
        Err(e) => {
            warnings.push(format!("cannot read {}: {e}; using defaults", path.display()));
            return Loaded { settings: Settings::default(), path: Some(path), created, warnings };
        }
    };
    let settings = parse(&text, &mut warnings);
    Loaded { settings, path: Some(path), created, warnings }
}

/// Parses settings text; invalid or missing values fall back to defaults
/// with a warning. Unknown sections (such as legacy `[overlay]`) are ignored.
pub fn parse(text: &str, warnings: &mut Vec<String>) -> Settings {
    let mut s = Settings::default();
    let doc = match DocumentMut::from_str(text) {
        Ok(d) => d,
        Err(e) => {
            warnings.push(format!("{FILE_NAME} is not valid TOML ({}); using defaults", e.to_string().trim()));
            return s;
        }
    };
    let get = |table: &str, key: &str| doc.get(table).and_then(|t| t.get(key));
    let mut bad = |table: &str, key: &str, want: &str| {
        warnings.push(format!("{FILE_NAME}: {table}.{key} must be {want}; using the default"))
    };

    macro_rules! read {
        ($table:literal, $key:literal, $conv:expr, $want:literal, $slot:expr) => {
            if let Some(item) = get($table, $key) {
                match $conv(item) {
                    Some(v) => $slot = v,
                    None => bad($table, $key, $want),
                }
            }
        };
    }
    let as_bool = |i: &Item| i.as_bool();
    let as_strings = |i: &Item| {
        i.as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect::<Vec<_>>())
    };
    let as_u32 = |i: &Item| i.as_integer().and_then(|v| u32::try_from(v).ok());

    let as_number = |i: &Item, max: f64| {
        let v = i.as_float().or_else(|| i.as_integer().and_then(|v| i32::try_from(v).ok()).map(f64::from))?;
        (v >= 0.0 && v <= max).then_some(v)
    };
    let as_speed = |i: &Item| as_number(i, 300.0).filter(|v| *v >= 1.0);
    let as_grace = |i: &Item| as_number(i, 600.0);

    read!("udp", "enabled", as_bool, "true or false", s.udp.enabled);
    read!("udp", "targets", as_strings, "a list of \"host:port\" strings", s.udp.targets);
    read!("udp", "hz", as_u32, "a whole number", s.udp.hz);
    read!("tracking", "trukari", as_bool, "true or false", s.tracking.trukari);
    read!("tracking", "ceiling_ets2_kmh", as_speed, "a number from 1 to 300", s.tracking.ceiling_ets2_kmh);
    read!("tracking", "ceiling_ats_mph", as_speed, "a number from 1 to 300", s.tracking.ceiling_ats_mph);
    read!("tracking", "grace_s", as_grace, "a number from 0 to 600", s.tracking.grace_s);
    s
}

fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aigakira-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(FILE_NAME)
    }

    #[test]
    fn first_run_creates_commented_file() {
        let path = tmp("create");
        let l = load_or_create(Some(path.clone()));
        assert!(l.created);
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
        assert_eq!(l.settings, Settings::default());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[udp]"));
        assert!(text.contains("127.0.0.1:45454"));
        assert!(text.contains("127.0.0.1:45455"));
        assert!(text.contains("127.0.0.1:45457"));
        assert!(text.contains("127.0.0.1:45458"));
        let l2 = load_or_create(Some(path.clone()));
        assert!(!l2.created);
        assert_eq!(l2.settings, l.settings);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn bad_values_warn_and_fall_back() {
        let mut w = Vec::new();
        let s = parse("[udp]\nenabled = \"yes\"\nhz = -1\n", &mut w);
        assert!(s.udp.enabled);
        assert_eq!(s.udp.hz, 30);
        assert_eq!(w.len(), 2, "{w:?}");

        let mut w = Vec::new();
        let s = parse("[tracking]\nceiling_ets2_kmh = 90\nceiling_ats_mph = nan\ngrace_s = -1.0\n", &mut w);
        assert_eq!(s.tracking, TrackingSettings { ceiling_ets2_kmh: 90.0, ..TrackingSettings::default() });
        assert_eq!(w.len(), 2, "{w:?}");

        let mut w = Vec::new();
        assert_eq!(parse("not [valid", &mut w), Settings::default());
        assert_eq!(w.len(), 1);
    }
}
