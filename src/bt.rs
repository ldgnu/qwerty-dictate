//! Bluetooth headset profile management through `pactl`.
//!
//! The logic is isolated behind the [`Runner`] trait so the profile switch/restore plan
//! can be tested with a fake `pactl`.

use crate::config::SourceMode;
use crate::json::Value;
use std::process::Command;
use std::thread;
use std::time::Duration;

/// Wait budget for PipeWire to expose the new profile's source/sink.
const WAIT_ATTEMPTS: usize = 25;
pub const WAIT_INTERVAL: Duration = Duration::from_millis(200);

pub trait Runner {
    fn run(&mut self, program: &str, args: &[&str]) -> Result<String, String>;
}

/// Real runner invoking external commands (`pactl`, ...). Forces `LC_ALL=C` so
/// `pactl` field labels are stable.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("cannot run {program}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{program} {} failed ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: String,
    pub sinks: u32,
    pub sources: u32,
    pub available: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub name: String,
    pub driver: String,
    pub active_profile: Option<String>,
    pub profiles: Vec<Profile>,
    pub properties: Vec<(String, String)>,
}

impl Card {
    pub fn prop(&self, key: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn is_bluetooth(&self) -> bool {
        self.driver.contains("bluez") || self.name.starts_with("bluez_card.")
    }

    pub fn is_connected(&self) -> bool {
        match self.prop("api.bluez5.connection") {
            Some(v) => v.eq_ignore_ascii_case("connected"),
            None => self.prop("bluez5.profile").is_some(),
        }
    }

    pub fn address(&self) -> Option<String> {
        if let Some(a) = self.prop("api.bluez5.address") {
            return Some(a.to_uppercase());
        }
        self.name
            .strip_prefix("bluez_card.")
            .map(|s| s.replace('_', ":").to_uppercase())
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }
}

/// Parse `pactl list cards` output (English or Spanish labels).
pub fn parse_cards(text: &str) -> Vec<Card> {
    let mut cards: Vec<Card> = Vec::new();
    let mut current: Option<Card> = None;
    let mut section = Section::None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("Card #") || line.starts_with("Tarjeta #") {
            if let Some(c) = current.take() {
                cards.push(c);
            }
            current = Some(Card {
                name: String::new(),
                driver: String::new(),
                active_profile: None,
                profiles: Vec::new(),
                properties: Vec::new(),
            });
            section = Section::None;
            continue;
        }
        let is_name = line.starts_with("Name:") || line.starts_with("Nombre:");
        if is_name {
            let val = field_value(line).to_string();
            if let Some(ref mut c) = current {
                if !c.name.is_empty() {
                    let done = current.take().unwrap();
                    cards.push(done);
                    current = Some(Card {
                        name: val,
                        driver: String::new(),
                        active_profile: None,
                        profiles: Vec::new(),
                        properties: Vec::new(),
                    });
                    section = Section::None;
                    continue;
                }
                c.name = val;
            } else {
                current = Some(Card {
                    name: val,
                    driver: String::new(),
                    active_profile: None,
                    profiles: Vec::new(),
                    properties: Vec::new(),
                });
            }
            section = Section::None;
            continue;
        }
        let Some(card) = current.as_mut() else {
            continue;
        };
        if line.starts_with("Driver:") || line.starts_with("Controlador:") {
            card.driver = field_value(line).to_string();
            section = Section::None;
            continue;
        }
        if line.starts_with("Active Profile:") || line.starts_with("Perfil Activo:") {
            let v = field_value(line).trim();
            if !v.is_empty() {
                card.active_profile = Some(v.to_string());
            }
            section = Section::None;
            continue;
        }
        if line == "Properties:" || line == "Propiedades:" {
            section = Section::Properties;
            continue;
        }
        if line == "Profiles:" || line == "Perfiles:" {
            section = Section::Profiles;
            continue;
        }
        if line == "Ports:" || line == "Puertos:" {
            section = Section::Ports;
            continue;
        }
        match section {
            Section::Properties => {
                if let Some((k, v)) = line.split_once(" = ") {
                    card.properties
                        .push((k.trim().to_string(), unquote(v.trim())));
                }
            }
            Section::Profiles => {
                if let Some(p) = parse_profile_line(line) {
                    card.profiles.push(p);
                }
            }
            _ => {}
        }
    }
    if let Some(c) = current.take() {
        cards.push(c);
    }
    cards
}

enum Section {
    None,
    Properties,
    Profiles,
    Ports,
}

fn field_value(line: &str) -> &str {
    line.split_once(':').map(|(_, v)| v.trim()).unwrap_or("")
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
        .to_string()
}

fn parse_profile_line(line: &str) -> Option<Profile> {
    // Profile id can contain ':' (e.g. output:hdmi-stereo); the separator is ": ".
    let (id, rest) = line.split_once(": ")?;
    let id = id.trim();
    if id.is_empty() || id.contains(' ') {
        return None;
    }
    let num = |labels: &[&str]| -> u32 {
        for label in labels {
            if let Some(idx) = rest.find(label) {
                let after = &rest[idx + label.len()..];
                let digits: String = after
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = digits.parse::<u32>() {
                    return n;
                }
            }
        }
        0
    };
    let sinks = num(&["sinks:", "destinos:"]);
    let sources = num(&["sources:", "fuentes:"]);
    let mut available = true;
    for label in ["available:", "disponible:"] {
        if let Some(idx) = rest.find(label) {
            let after = rest[idx + label.len()..].trim_start();
            let word: String = after.chars().take_while(|c| c.is_alphabetic()).collect();
            let w = word.to_lowercase();
            available = matches!(w.as_str(), "yes" | "sí" | "si" | "true");
            break;
        }
    }
    Some(Profile {
        id: id.to_string(),
        sinks,
        sources,
        available,
    })
}

pub fn find_bluetooth_card(cards: &[Card]) -> Option<&Card> {
    cards
        .iter()
        .find(|c| c.is_bluetooth() && c.is_connected() && !c.name.is_empty())
}

fn normalize_profile_id(id: &str) -> String {
    id.trim().to_ascii_lowercase().replace('_', "-")
}

/// Whether a profile id is an HFP/HSP headset profile (PipeWire `headset-head-unit*`,
/// PulseAudio `headset_head_unit`, and similar names).
fn is_hfp_profile(id: &str) -> bool {
    let n = normalize_profile_id(id);
    n.starts_with("headset-head-unit")
        || n.starts_with("headset-hfp")
        || n.starts_with("headset-hsp")
        || n.starts_with("headset-audio-gateway")
        || n.starts_with("hsp-hfp")
        || n == "headset"
}

/// Choose the best microphone-capable HFP profile of a Bluetooth card.
pub fn choose_hfp_profile(card: &Card) -> Option<String> {
    const PREFERRED: [&str; 3] = [
        "headset-head-unit-msbc",
        "headset-head-unit-cvsd",
        "headset-head-unit",
    ];
    for pref in PREFERRED {
        if let Some(p) = card.profile(pref)
            && p.available
            && p.sources > 0
        {
            return Some(p.id.clone());
        }
        if let Some(p) = card
            .profiles
            .iter()
            .find(|p| normalize_profile_id(&p.id) == pref && p.available && p.sources > 0)
        {
            return Some(p.id.clone());
        }
    }
    if let Some(p) = card
        .profiles
        .iter()
        .find(|p| is_hfp_profile(&p.id) && p.available && p.sources > 0)
    {
        return Some(p.id.clone());
    }
    card.profiles
        .iter()
        .find(|p| {
            let n = normalize_profile_id(&p.id);
            (n.contains("headset") || n.contains("hfp") || n.contains("hsp"))
                && p.available
                && p.sources > 0
        })
        .map(|p| p.id.clone())
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceEntry {
    pub index: String,
    pub name: String,
}

pub fn parse_short_sources(text: &str) -> Vec<SourceEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let index = parts.next()?.to_string();
            let name = parts.next()?.to_string();
            Some(SourceEntry { index, name })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct SinkEntry {
    pub index: String,
    pub name: String,
}

pub fn parse_short_sinks(text: &str) -> Vec<SinkEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let index = parts.next()?.to_string();
            let name = parts.next()?.to_string();
            Some(SinkEntry { index, name })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct SinkInputEntry {
    pub id: String,
    pub sink_index: String,
}

pub fn parse_short_sink_inputs(text: &str) -> Vec<SinkInputEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let id = parts.next()?.to_string();
            let sink_index = parts.next()?.to_string();
            Some(SinkInputEntry { id, sink_index })
        })
        .collect()
}

/// Find the PipeWire source created for a Bluetooth card's HFP profile
/// (`bluez_input.<MAC>` or `bluez_input.<MAC_with_underscores>`).
pub fn find_bluez_source(sources: &[SourceEntry], card: &Card) -> Option<String> {
    let addr = card.address();
    let card_suffix = card
        .name
        .strip_prefix("bluez_card.")
        .map(|s| s.to_uppercase());
    sources
        .iter()
        .find(|s| {
            let name = s.name.to_uppercase();
            if !name.starts_with("BLUEZ_INPUT.") || name.ends_with(".MONITOR") {
                return false;
            }
            if let Some(ref addr) = addr
                && name.contains(addr)
            {
                return true;
            }
            if let Some(ref suffix) = card_suffix
                && name.contains(suffix)
            {
                return true;
            }
            addr.is_none() && card_suffix.is_none()
        })
        .map(|s| s.name.clone())
}

/// Persisted Bluetooth state, stored in `session.json` before any profile change.
#[derive(Clone, Debug, PartialEq)]
pub struct BtSaved {
    pub card: String,
    pub address: Option<String>,
    pub original_profile: String,
    pub target_profile: String,
    pub original_default_sink: Option<String>,
    pub original_default_source: Option<String>,
    pub moved_sink_inputs: Vec<(String, String)>, // (sink-input id, sink name)
    pub restored: bool,
}

impl BtSaved {
    pub fn to_json(&self) -> Value {
        let moved = self
            .moved_sink_inputs
            .iter()
            .map(|(id, sink)| {
                Value::object(vec![
                    ("id", Value::String(id.clone())),
                    ("sink", Value::String(sink.clone())),
                ])
            })
            .collect();
        let opt = |v: &Option<String>| match v {
            Some(s) => Value::String(s.clone()),
            None => Value::Null,
        };
        Value::object(vec![
            ("card", Value::String(self.card.clone())),
            ("address", opt(&self.address)),
            (
                "original_profile",
                Value::String(self.original_profile.clone()),
            ),
            ("target_profile", Value::String(self.target_profile.clone())),
            ("original_default_sink", opt(&self.original_default_sink)),
            (
                "original_default_source",
                opt(&self.original_default_source),
            ),
            ("moved_sink_inputs", Value::Array(moved)),
            ("restored", Value::Bool(self.restored)),
        ])
    }

    pub fn from_json(v: &Value) -> Result<Self, String> {
        let card = v
            .get("card")
            .and_then(Value::as_str)
            .ok_or("session: bt.card missing")?
            .to_string();
        let original_profile = v
            .get("original_profile")
            .and_then(Value::as_str)
            .ok_or("session: bt.original_profile missing")?
            .to_string();
        let target_profile = v
            .get("target_profile")
            .and_then(Value::as_str)
            .unwrap_or(&original_profile)
            .to_string();
        let opt_str = |key: &str| v.get(key).and_then(Value::as_str).map(|s| s.to_string());
        let moved = v
            .get("moved_sink_inputs")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.as_str()?.to_string();
                        let sink = item.get("sink")?.as_str()?.to_string();
                        Some((id, sink))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(BtSaved {
            card,
            address: opt_str("address"),
            original_profile,
            target_profile,
            original_default_sink: opt_str("original_default_sink"),
            original_default_source: opt_str("original_default_source"),
            moved_sink_inputs: moved,
            restored: v.get("restored").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// `pactl` wrapper over an injectable [`Runner`].
pub struct Pulse<R: Runner> {
    pub runner: R,
    pub poll_interval: Duration,
}

impl<R: Runner> Pulse<R> {
    pub fn new(runner: R) -> Self {
        Pulse {
            runner,
            poll_interval: WAIT_INTERVAL,
        }
    }

    fn pactl(&mut self, args: &[&str]) -> Result<String, String> {
        self.runner.run("pactl", args)
    }

    pub fn list_cards(&mut self) -> Result<Vec<Card>, String> {
        Ok(parse_cards(&self.pactl(&["list", "cards"])?))
    }

    pub fn default_sink(&mut self) -> Result<Option<String>, String> {
        let s = self.pactl(&["get-default-sink"])?.trim().to_string();
        Ok((!s.is_empty()).then_some(s))
    }

    pub fn default_source(&mut self) -> Result<Option<String>, String> {
        let s = self.pactl(&["get-default-source"])?.trim().to_string();
        Ok((!s.is_empty()).then_some(s))
    }

    pub fn short_sources(&mut self) -> Result<Vec<SourceEntry>, String> {
        Ok(parse_short_sources(
            &self.pactl(&["list", "short", "sources"])?,
        ))
    }

    pub fn short_sinks(&mut self) -> Result<Vec<SinkEntry>, String> {
        Ok(parse_short_sinks(&self.pactl(&["list", "short", "sinks"])?))
    }

    pub fn short_sink_inputs(&mut self) -> Result<Vec<SinkInputEntry>, String> {
        Ok(parse_short_sink_inputs(&self.pactl(&[
            "list",
            "short",
            "sink-inputs",
        ])?))
    }

    pub fn set_card_profile(&mut self, card: &str, profile: &str) -> Result<(), String> {
        self.pactl(&["set-card-profile", card, profile]).map(|_| ())
    }

    pub fn set_default_sink(&mut self, sink: &str) -> Result<(), String> {
        self.pactl(&["set-default-sink", sink]).map(|_| ())
    }

    pub fn set_default_source(&mut self, source: &str) -> Result<(), String> {
        self.pactl(&["set-default-source", source]).map(|_| ())
    }

    pub fn move_sink_input(&mut self, id: &str, sink: &str) -> Result<(), String> {
        self.pactl(&["move-sink-input", id, sink]).map(|_| ())
    }

    fn sleep_poll(&self) {
        if !self.poll_interval.is_zero() {
            thread::sleep(self.poll_interval);
        }
    }
}

/// Result of preparing the capture source: either a plain source or a BT profile switch.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturePlan {
    pub source: String,
    pub bt: Option<BtSaved>,
}

/// Decide which source to capture from, switching the Bluetooth card to HFP when needed.
/// On failure after a switch, the original profile is restored before returning the error.
pub fn resolve_source<R: Runner>(
    pulse: &mut Pulse<R>,
    mode: SourceMode,
    on_saved: &mut dyn FnMut(&BtSaved) -> Result<(), String>,
) -> Result<CapturePlan, String> {
    if mode == SourceMode::Default {
        let source = pulse
            .default_source()?
            .ok_or_else(|| "no default audio source".to_string())?;
        return Ok(CapturePlan { source, bt: None });
    }
    let cards = pulse.list_cards()?;
    let Some(card) = find_bluetooth_card(&cards).cloned() else {
        if mode == SourceMode::Bluetooth {
            return Err("no connected Bluetooth audio card".to_string());
        }
        let source = pulse
            .default_source()?
            .ok_or_else(|| "no default audio source".to_string())?;
        return Ok(CapturePlan { source, bt: None });
    };
    let active = card
        .active_profile
        .clone()
        .unwrap_or_else(|| "off".to_string());
    let already_hfp = is_hfp_profile(&active);
    let a2dp = active.starts_with("a2dp-sink");
    let should_switch = if already_hfp {
        false
    } else if mode == SourceMode::Auto {
        a2dp
    } else {
        // explicit bluetooth mode: switch whenever a HFP profile exists
        true
    };
    if !should_switch && !already_hfp {
        let source = pulse
            .default_source()?
            .ok_or_else(|| "no default audio source".to_string())?;
        return Ok(CapturePlan { source, bt: None });
    }

    let target = if already_hfp {
        active.clone()
    } else {
        choose_hfp_profile(&card).ok_or_else(|| {
            format!(
                "Bluetooth card {} has no available HFP profile with microphone",
                card.name
            )
        })?
    };

    let original_default_sink = pulse.default_sink()?;
    let original_default_source = pulse.default_source()?;
    // Save sink inputs that play through this Bluetooth card's A2DP sink.
    let sink_prefix = card
        .name
        .strip_prefix("bluez_card.")
        .map(|s| format!("BLUEZ_OUTPUT.{}", s.to_uppercase()));
    let sinks = pulse.short_sinks()?;
    let inputs = pulse.short_sink_inputs()?;
    let mut moved_sink_inputs = Vec::new();
    if let Some(ref prefix) = sink_prefix {
        for input in &inputs {
            if let Some(sink) = sinks.iter().find(|s| s.index == input.sink_index)
                && sink.name.to_uppercase().starts_with(prefix)
            {
                moved_sink_inputs.push((input.id.clone(), sink.name.clone()));
            }
        }
    }

    let mut saved = BtSaved {
        card: card.name.clone(),
        address: card.address(),
        original_profile: active.clone(),
        target_profile: target.clone(),
        original_default_sink,
        original_default_source,
        moved_sink_inputs,
        restored: false,
    };

    // Persist the pre-switch state before touching any profile (crash recovery).
    on_saved(&saved)?;
    if !already_hfp {
        pulse.set_card_profile(&saved.card, &saved.target_profile)?;
    }

    let wait_result: Result<Option<String>, String> = (|| {
        for attempt in 0..WAIT_ATTEMPTS {
            let sources = pulse.short_sources()?;
            if let Some(found) = find_bluez_source(&sources, &card) {
                return Ok(Some(found));
            }
            if attempt + 1 < WAIT_ATTEMPTS {
                pulse.sleep_poll();
            }
        }
        Ok(None)
    })();

    let source = match wait_result {
        Ok(Some(source)) => source,
        Ok(None) => {
            // Guaranteed rollback if the HFP source never shows up.
            let restore_res = restore_bt(pulse, &mut saved);
            let _ = on_saved(&saved);
            let mut msg = format!(
                "Bluetooth card {} switched to {} but no bluez_input source appeared",
                card.name, target
            );
            if let Err(e) = restore_res {
                msg.push_str(&format!("; restore failed: {e}"));
            }
            return Err(msg);
        }
        Err(e) => {
            // Rollback even when polling sources fails (e.g. pactl hiccup).
            let restore_res = restore_bt(pulse, &mut saved);
            let _ = on_saved(&saved);
            let mut msg = format!(
                "Bluetooth card {} switched to {} but listing sources failed: {e}",
                card.name, target
            );
            if let Err(re) = restore_res {
                msg.push_str(&format!("; restore failed: {re}"));
            }
            return Err(msg);
        }
    };

    Ok(CapturePlan {
        source,
        bt: Some(saved),
    })
}

/// Restore the original Bluetooth profile, default sink/source and moved sink inputs.
/// Idempotent: calling it twice does nothing the second time.
pub fn restore_bt<R: Runner>(pulse: &mut Pulse<R>, saved: &mut BtSaved) -> Result<(), String> {
    if saved.restored {
        return Ok(());
    }
    let mut errors: Vec<String> = Vec::new();

    if let Err(e) = pulse.set_card_profile(&saved.card, &saved.original_profile) {
        errors.push(e);
    }

    if saved.original_profile.starts_with("a2dp-sink") {
        // Wait for the A2DP sink to come back after the profile change.
        let sink_prefix = saved
            .card
            .strip_prefix("bluez_card.")
            .map(|s| format!("BLUEZ_OUTPUT.{}", s.to_uppercase()));
        for attempt in 0..WAIT_ATTEMPTS {
            if let Ok(sinks) = pulse.short_sinks() {
                let present = sink_prefix.as_ref().is_none_or(|prefix| {
                    sinks
                        .iter()
                        .any(|s| s.name.to_uppercase().starts_with(prefix))
                });
                if present {
                    break;
                }
            }
            if attempt + 1 < WAIT_ATTEMPTS {
                pulse.sleep_poll();
            }
        }
    }

    if let Some(ref sink) = saved.original_default_sink
        && let Err(e) = pulse.set_default_sink(sink)
    {
        errors.push(e);
    }
    if let Some(ref source) = saved.original_default_source
        && let Err(e) = pulse.set_default_source(source)
    {
        errors.push(e);
    }

    if !saved.moved_sink_inputs.is_empty() {
        match (pulse.short_sinks(), pulse.short_sink_inputs()) {
            (Ok(sinks), Ok(inputs)) => {
                for (id, sink_name) in &saved.moved_sink_inputs {
                    let Some(target) = sinks.iter().find(|s| &s.name == sink_name) else {
                        continue;
                    };
                    let Some(current) = inputs.iter().find(|i| &i.id == id) else {
                        continue;
                    };
                    if current.sink_index == target.index {
                        continue;
                    }
                    if let Err(e) = pulse.move_sink_input(id, sink_name) {
                        errors.push(e);
                    }
                }
            }
            (Err(e), _) | (_, Err(e)) => errors.push(e),
        }
    }

    if errors.is_empty() {
        saved.restored = true;
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_CARDS: &str = include_str!("../tests/fixtures/pactl_list_cards.txt");

    #[test]
    fn parses_real_fixture() {
        let cards = parse_cards(FIXTURE_CARDS);
        assert_eq!(cards.len(), 4);
        let bt = find_bluetooth_card(&cards).unwrap();
        assert_eq!(bt.name, "bluez_card.00_A4_1C_50_E9_99");
        assert_eq!(bt.driver, "module-bluez5-device.c");
        assert_eq!(bt.active_profile.as_deref(), Some("a2dp-sink"));
        assert_eq!(bt.address().as_deref(), Some("00:A4:1C:50:E9:99"));
        assert!(bt.profiles.len() >= 5);
        let hfp = bt.profile("headset-head-unit").unwrap();
        assert_eq!((hfp.sinks, hfp.sources, hfp.available), (1, 1, true));
        let a2dp = bt.profile("a2dp-sink").unwrap();
        assert_eq!((a2dp.sources, a2dp.available), (0, true));
        assert_eq!(choose_hfp_profile(bt).as_deref(), Some("headset-head-unit"));
        // non-bt cards parsed as well
        assert_eq!(cards[0].name, "alsa_card.pci-0000_03_00.1");
        assert_eq!(cards[0].active_profile.as_deref(), Some("off"));
        assert!(cards[3].profile("off").unwrap().available);
    }

    #[test]
    fn prefers_msbc_and_cvsd() {
        let text = "\
Card #1
\tName: bluez_card.AA_BB
\tDriver: module-bluez5-device.c
\tProfiles:
\t\toff: Off (sinks: 0, sources: 0, priority: 0, available: yes)
\t\theadset-head-unit: HSP (sinks: 1, sources: 1, priority: 5, available: yes)
\t\theadset-head-unit-cvsd: HSP CVSD (sinks: 1, sources: 1, priority: 6, available: yes)
\t\theadset-head-unit-msbc: HSP mSBC (sinks: 1, sources: 1, priority: 7, available: yes)
\tActive Profile: a2dp-sink
";
        let cards = parse_cards(text);
        assert_eq!(
            choose_hfp_profile(&cards[0]).as_deref(),
            Some("headset-head-unit-msbc")
        );
        let text2 = "\
Card #1
\tName: bluez_card.AA_BB
\tDriver: module-bluez5-device.c
\tProfiles:
\t\theadset-head-unit: HSP (sinks: 1, sources: 1, priority: 5, available: yes)
\t\theadset-head-unit-cvsd: HSP CVSD (sinks: 1, sources: 1, priority: 6, available: yes)
\t\theadset-head-unit-msbc: HSP mSBC (sinks: 1, sources: 1, priority: 7, available: no)
\tActive Profile: a2dp-sink
";
        let cards2 = parse_cards(text2);
        assert_eq!(
            choose_hfp_profile(&cards2[0]).as_deref(),
            Some("headset-head-unit-cvsd")
        );
        let text3 = "\
Card #1
\tName: bluez_card.AA_BB
\tDriver: module-bluez5-device.c
\tProfiles:
\t\theadset-head-unit: HSP (sinks: 1, sources: 1, priority: 5, available: no)
\tActive Profile: a2dp-sink
";
        assert_eq!(choose_hfp_profile(&parse_cards(text3)[0]), None);
    }

    #[test]
    fn parses_spanish_labels() {
        let text = "\
Tarjeta #12799
\tNombre: bluez_card.00_A4_1C_50_E9_99
\tControlador: module-bluez5-device.c
\tPropiedades:
\t\tdevice.api = \"bluez5\"
\t\tapi.bluez5.connection = \"connected\"
\t\tapi.bluez5.address = \"00:A4:1C:50:E9:99\"
\tPerfiles:
\t\toff: Apagado (destinos: 0, fuentes: 0, prioridad: 0, disponible: sí)
\t\theadset-head-unit: Headset Head Unit (destinos: 1, fuentes: 1, prioridad: 5, disponible: sí)
\tPerfil Activo: a2dp-sink
";
        let cards = parse_cards(text);
        assert_eq!(cards.len(), 1);
        let bt = find_bluetooth_card(&cards).unwrap();
        assert_eq!(bt.active_profile.as_deref(), Some("a2dp-sink"));
        assert_eq!(choose_hfp_profile(bt).as_deref(), Some("headset-head-unit"));
    }

    #[test]
    fn finds_matching_bluez_source() {
        let card = parse_cards(FIXTURE_CARDS)
            .into_iter()
            .find(|c| c.is_bluetooth())
            .unwrap();
        let sources = parse_short_sources(
            "59\talsa_input.usb-DODO.pro-input-0\tPipeWire\ts16le 1ch 48000Hz\tRUNNING\n\
             26979\tbluez_input.00:A4:1C:50:E9:99\tPipeWire\tfloat32le 1ch 48000Hz\tSUSPENDED\n",
        );
        assert_eq!(
            find_bluez_source(&sources, &card).as_deref(),
            Some("bluez_input.00:A4:1C:50:E9:99")
        );
        let other = "\
Card #1
\tName: bluez_card.11_22_33_44_55_66
\tDriver: module-bluez5-device.c
\tProperties:
\t\tapi.bluez5.connection = \"connected\"
\t\tapi.bluez5.address = \"11:22:33:44:55:66\"
\tActive Profile: headset-head-unit
";
        let other_card = parse_cards(other).remove(0);
        assert_eq!(find_bluez_source(&sources, &other_card), None);
    }

    #[test]
    fn parses_short_lists() {
        let sinks = parse_short_sinks(
            "58\talsa_output.a\tPipeWire\ts16le\n12800\tbluez_output.00_A4_1C_50_E9_99.1\tPipeWire\ts16le\n",
        );
        assert_eq!(sinks[1].index, "12800");
        assert_eq!(sinks[1].name, "bluez_output.00_A4_1C_50_E9_99.1");
        let inputs =
            parse_short_sink_inputs("24374\t12800\t926\tPipeWire\tfloat32le 2ch 48000Hz\n");
        assert_eq!(inputs[0].id, "24374");
        assert_eq!(inputs[0].sink_index, "12800");
    }

    struct FakeRunner {
        calls: Vec<String>,
        cards: String,
        default_sink: String,
        default_source: String,
        sources_before: String,
        sources_hfp: String,
        sinks_before: String,
        sinks_hfp: String,
        sinks_a2dp: String,
        sink_inputs: String,
        sink_inputs_after_hfp: String,
        hfp_active: bool,
        input_moved_away: bool,
        fail_switch: bool,
        source_never_appears: bool,
        fail_sources_list_after_switch: bool,
    }

    impl FakeRunner {
        fn new(cards: &str) -> Self {
            FakeRunner {
                calls: Vec::new(),
                cards: cards.to_string(),
                default_sink: "bluez_output.00_A4_1C_50_E9_99.1".to_string(),
                default_source: "alsa_input.usb-DODO.pro-input-0".to_string(),
                sources_before: "59\talsa_input.usb-DODO.pro-input-0\tPipeWire\ts16le\n".to_string(),
                sources_hfp: "59\talsa_input.usb-DODO.pro-input-0\tPipeWire\ts16le\n26979\tbluez_input.00:A4:1C:50:E9:99\tPipeWire\tfloat32le\n".to_string(),
                sinks_before: "58\talsa_output.usb\tPipeWire\ts16le\n12800\tbluez_output.00_A4_1C_50_E9_99.1\tPipeWire\ts16le\n".to_string(),
                sinks_hfp: "58\talsa_output.usb\tPipeWire\ts16le\n26977\tbluez_output.00_A4_1C_50_E9_99.1\tPipeWire\ts16le\n".to_string(),
                sinks_a2dp: "58\talsa_output.usb\tPipeWire\ts16le\n12800\tbluez_output.00_A4_1C_50_E9_99.1\tPipeWire\ts16le\n".to_string(),
                sink_inputs: "24374\t12800\t926\tPipeWire\tfloat32le\n".to_string(),
                sink_inputs_after_hfp: "24374\t58\t926\tPipeWire\tfloat32le\n".to_string(),
                hfp_active: false,
                input_moved_away: false,
                fail_switch: false,
                source_never_appears: false,
                fail_sources_list_after_switch: false,
            }
        }
    }

    impl Runner for FakeRunner {
        fn run(&mut self, program: &str, args: &[&str]) -> Result<String, String> {
            assert_eq!(program, "pactl");
            self.calls.push(args.join(" "));
            match args {
                ["list", "cards"] => Ok(self.cards.clone()),
                ["get-default-sink"] => Ok(self.default_sink.clone()),
                ["get-default-source"] => Ok(self.default_source.clone()),
                ["list", "short", "sources"] => {
                    if self.hfp_active && self.fail_sources_list_after_switch {
                        Err("fake short_sources failure".to_string())
                    } else if self.hfp_active && !self.source_never_appears {
                        Ok(self.sources_hfp.clone())
                    } else {
                        Ok(self.sources_before.clone())
                    }
                }
                ["list", "short", "sinks"] => {
                    if self.hfp_active {
                        Ok(self.sinks_hfp.clone())
                    } else if self.default_sink.starts_with("bluez") {
                        Ok(self.sinks_a2dp.clone())
                    } else {
                        Ok(self.sinks_before.clone())
                    }
                }
                ["list", "short", "sink-inputs"] => {
                    if self.input_moved_away {
                        Ok(self.sink_inputs_after_hfp.clone())
                    } else {
                        Ok(self.sink_inputs.clone())
                    }
                }
                ["set-card-profile", _, profile] => {
                    if self.fail_switch && profile.starts_with("headset") {
                        return Err("fake switch failure".to_string());
                    }
                    if profile.starts_with("headset") {
                        self.hfp_active = true;
                        self.input_moved_away = true;
                    } else {
                        self.hfp_active = false;
                    }
                    Ok(String::new())
                }
                ["move-sink-input", _, _] => {
                    self.input_moved_away = false;
                    Ok(String::new())
                }
                ["set-default-sink", _] | ["set-default-source", _] => Ok(String::new()),
                other => Err(format!("unexpected pactl args: {other:?}")),
            }
        }
    }

    #[test]
    fn auto_switches_to_hfp_and_restores() {
        let mut pulse = Pulse::new(FakeRunner::new(FIXTURE_CARDS));
        pulse.poll_interval = Duration::ZERO;
        let plan = resolve_source(&mut pulse, SourceMode::Auto, &mut |_| Ok(())).unwrap();
        assert_eq!(plan.source, "bluez_input.00:A4:1C:50:E9:99");
        let mut bt = plan.bt.unwrap();
        assert_eq!(bt.card, "bluez_card.00_A4_1C_50_E9_99");
        assert_eq!(bt.original_profile, "a2dp-sink");
        assert_eq!(bt.target_profile, "headset-head-unit");
        assert_eq!(
            bt.original_default_sink.as_deref(),
            Some("bluez_output.00_A4_1C_50_E9_99.1")
        );
        assert_eq!(
            bt.original_default_source.as_deref(),
            Some("alsa_input.usb-DODO.pro-input-0")
        );
        assert_eq!(
            bt.moved_sink_inputs,
            vec![(
                "24374".to_string(),
                "bluez_output.00_A4_1C_50_E9_99.1".to_string()
            )]
        );
        assert!(!bt.restored);
        assert!(pulse.runner.calls.contains(
            &"set-card-profile bluez_card.00_A4_1C_50_E9_99 headset-head-unit".to_string()
        ));

        let before_restore = pulse.runner.calls.len();
        restore_bt(&mut pulse, &mut bt).unwrap();
        assert!(bt.restored);
        let restore_calls = &pulse.runner.calls[before_restore..];
        assert_eq!(
            restore_calls[0],
            "set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink"
        );
        assert!(
            restore_calls
                .contains(&"set-default-sink bluez_output.00_A4_1C_50_E9_99.1".to_string())
        );
        assert!(
            restore_calls
                .contains(&"set-default-source alsa_input.usb-DODO.pro-input-0".to_string())
        );
        assert!(
            restore_calls
                .contains(&"move-sink-input 24374 bluez_output.00_A4_1C_50_E9_99.1".to_string())
        );

        // idempotent second restore: no new commands
        let calls_after = pulse.runner.calls.len();
        restore_bt(&mut pulse, &mut bt).unwrap();
        assert_eq!(pulse.runner.calls.len(), calls_after);
    }

    #[test]
    fn default_mode_does_not_touch_bt() {
        let mut pulse = Pulse::new(FakeRunner::new(FIXTURE_CARDS));
        pulse.poll_interval = Duration::ZERO;
        let plan = resolve_source(&mut pulse, SourceMode::Default, &mut |_| Ok(())).unwrap();
        assert_eq!(plan.source, "alsa_input.usb-DODO.pro-input-0");
        assert!(plan.bt.is_none());
        assert!(
            pulse
                .runner
                .calls
                .iter()
                .all(|c| !c.starts_with("set-card-profile"))
        );
    }

    #[test]
    fn switch_failure_restores_and_errors() {
        let mut fake = FakeRunner::new(FIXTURE_CARDS);
        fake.fail_switch = true;
        let mut pulse = Pulse::new(fake);
        pulse.poll_interval = Duration::ZERO;
        let err = resolve_source(&mut pulse, SourceMode::Auto, &mut |_| Ok(())).unwrap_err();
        assert!(err.contains("fake switch failure"));
        // no source switch happened, so nothing to restore beyond the failed call
        assert!(!pulse.runner.calls.iter().any(|c| c.contains("a2dp-sink")));
    }

    #[test]
    fn missing_source_after_switch_rolls_back() {
        let mut fake = FakeRunner::new(FIXTURE_CARDS);
        fake.source_never_appears = true;
        let mut pulse = Pulse::new(fake);
        pulse.poll_interval = Duration::ZERO;
        let err = resolve_source(&mut pulse, SourceMode::Auto, &mut |_| Ok(())).unwrap_err();
        assert!(err.contains("no bluez_input source"));
        let calls = &pulse.runner.calls;
        let switch_idx = calls
            .iter()
            .position(|c| c == "set-card-profile bluez_card.00_A4_1C_50_E9_99 headset-head-unit")
            .unwrap();
        let rollback_idx = calls
            .iter()
            .position(|c| c == "set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink")
            .unwrap();
        assert!(rollback_idx > switch_idx);
        assert!(calls.contains(&"set-default-sink bluez_output.00_A4_1C_50_E9_99.1".to_string()));
        assert!(calls.contains(&"set-default-source alsa_input.usb-DODO.pro-input-0".to_string()));
    }

    #[test]
    fn bluetooth_mode_without_card_errors() {
        let no_bt = "\
Card #49
\tName: alsa_card.pci
\tDriver: alsa
\tActive Profile: off
";
        let mut pulse = Pulse::new(FakeRunner::new(no_bt));
        pulse.poll_interval = Duration::ZERO;
        assert!(resolve_source(&mut pulse, SourceMode::Bluetooth, &mut |_| Ok(())).is_err());
        let plan = resolve_source(&mut pulse, SourceMode::Auto, &mut |_| Ok(())).unwrap();
        assert_eq!(plan.source, "alsa_input.usb-DODO.pro-input-0");
        assert!(plan.bt.is_none());
    }

    #[test]
    fn recognizes_underscore_and_other_hfp_profile_ids() {
        for id in [
            "headset-head-unit",
            "headset-head-unit-msbc",
            "headset_head_unit",
            "HEADSET_HEAD_UNIT",
            "headset-hfp",
            "headset_hsp",
            "hsp-hfp",
            "headset-audio-gateway",
            "headset",
        ] {
            assert!(is_hfp_profile(id), "{id} should be HFP");
        }
        for id in ["a2dp-sink", "a2dp_sink", "off", "headset-output"] {
            assert!(!is_hfp_profile(id), "{id} should not be HFP");
        }
        let text = "\
Card #1
	Name: bluez_card.AA_BB
	Driver: module-bluez5-device.c
	Profiles:
		off: Off (sinks: 0, sources: 0, priority: 0, available: yes)
		a2dp-sink: A2DP (sinks: 1, sources: 0, priority: 10, available: yes)
		headset_head_unit: HSP/HFP (sinks: 1, sources: 1, priority: 5, available: yes)
	Active Profile: a2dp-sink
";
        let cards = parse_cards(text);
        assert_eq!(
            choose_hfp_profile(&cards[0]).as_deref(),
            Some("headset_head_unit")
        );
    }

    #[test]
    fn short_sources_error_after_switch_rolls_back() {
        let mut fake = FakeRunner::new(FIXTURE_CARDS);
        fake.fail_sources_list_after_switch = true;
        let mut pulse = Pulse::new(fake);
        pulse.poll_interval = Duration::ZERO;
        let err = resolve_source(&mut pulse, SourceMode::Auto, &mut |_| Ok(())).unwrap_err();
        assert!(err.contains("listing sources failed"), "{err}");
        assert!(err.contains("fake short_sources failure"), "{err}");
        let calls = &pulse.runner.calls;
        let switch_idx = calls
            .iter()
            .position(|c| c == "set-card-profile bluez_card.00_A4_1C_50_E9_99 headset-head-unit")
            .unwrap();
        let rollback_idx = calls
            .iter()
            .position(|c| c == "set-card-profile bluez_card.00_A4_1C_50_E9_99 a2dp-sink")
            .unwrap();
        assert!(rollback_idx > switch_idx);
        assert!(calls.contains(&"set-default-sink bluez_output.00_A4_1C_50_E9_99.1".to_string()));
        assert!(calls.contains(&"set-default-source alsa_input.usb-DODO.pro-input-0".to_string()));
    }

    #[test]
    fn json_roundtrip_bt_saved() {
        let saved = BtSaved {
            card: "bluez_card.AA_BB".into(),
            address: Some("AA:BB".into()),
            original_profile: "a2dp-sink".into(),
            target_profile: "headset-head-unit".into(),
            original_default_sink: Some("sink".into()),
            original_default_source: None,
            moved_sink_inputs: vec![("1".into(), "bluez_output.AA_BB.1".into())],
            restored: false,
        };
        let v = saved.to_json();
        let parsed = BtSaved::from_json(&crate::json::parse(&v.to_json()).unwrap()).unwrap();
        assert_eq!(parsed, saved);
    }
}
