//! Never save over a place rustudio couldn't read completely (headless fork).
//!
//! Roblox adds property types and file chunks with Studio updates. rbx-dom's
//! decoders don't fail on ones they don't know: they skip them with a log
//! line, so a place from a newer Studio opens fine and saving it back would
//! silently delete that data. Opening a file therefore:
//!
//! 1. records what the decoders skipped or converted (their log lines), and
//! 2. round-trips what was loaded (encode → decode) and compares it with the
//!    file, so a loss in the encoder or in rustudio's own loading shows too.
//!
//! Any finding makes the file *lossy*: `--serve` then refuses to save over it
//! (saving to another path still works and reports the findings).

use rustudio_core::doc::Document;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::WeakDom;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// At most this many findings are kept per file (the first ones say enough).
const MAX_ISSUES: usize = 50;

static CAPTURE: Mutex<Option<Vec<String>>> = Mutex::new(None);

struct Logger;
static LOGGER: Logger = Logger;

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn || (m.target().starts_with("rbx_") && m.level() <= log::Level::Info)
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let rbx = r.target().starts_with("rbx_");
        let msg = r.args().to_string();
        // rbx-dom's warnings are all "this wasn't read as written"; an
        // unknown chunk is only an info line but is skipped data all the same.
        if rbx && (r.level() <= log::Level::Warn || msg.starts_with("Unknown")) {
            if let Ok(mut c) = CAPTURE.lock() {
                if let Some(list) = c.as_mut() {
                    if list.len() < MAX_ISSUES {
                        list.push(msg.lines().next().unwrap_or_default().to_string());
                    }
                }
            }
        }
        if r.level() <= log::Level::Warn {
            eprintln!("{} {}: {msg}", r.level(), r.target());
        }
    }
    fn flush(&self) {}
}

/// Routes `log` records here (rustudio installs no logger of its own).
pub fn install() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

/// What opening a file couldn't keep. Empty: saving over it loses nothing.
pub fn check(path: &Path, loaded: &Document) -> Vec<String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return vec![format!("couldn't re-read the file: {e}")],
    };
    if let Ok(mut c) = CAPTURE.lock() {
        *c = Some(Vec::new());
    }
    let original = Document::decode(&bytes);
    let mut issues = CAPTURE.lock().ok().and_then(|mut c| c.take()).unwrap_or_default();
    let original = match original {
        Ok(d) => d,
        Err(e) => return vec![format!("couldn't decode the file: {e}")],
    };
    let xml = Document::kind_for(path).is_some_and(|(_, xml)| xml);
    match loaded.encode_all(xml).and_then(|b| Document::decode(&b)) {
        Ok(saved) => compare(&original, &saved, &mut issues),
        Err(e) => issues.push(format!("couldn't encode it back: {e}")),
    }
    issues.truncate(MAX_ISSUES);
    issues
}

/// Everything in `a` (the file) that `b` (what a save would write) lacks or
/// holds differently. Additions in `b` are fine: rustudio adds the services
/// every DataModel has, as Studio does.
pub fn compare(a: &WeakDom, b: &WeakDom, issues: &mut Vec<String>) {
    let mut map: HashMap<Ref, Ref> = HashMap::new();
    let mut refs: Vec<(String, Ref, Ref)> = Vec::new();
    walk(a, b, a.root_ref(), b.root_ref(), "game".into(), &mut map, &mut refs, issues);
    for (at, ar, br) in refs {
        let expected = if ar.is_none() { Some(Ref::none()) } else { map.get(&ar).copied() };
        // (A reference to something outside the file, or that was dropped,
        // is reported where the instance itself went missing.)
        if expected.is_some_and(|e| e != br) && issues.len() < MAX_ISSUES {
            issues.push(format!("{at} points somewhere else after saving"));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk(
    a: &WeakDom,
    b: &WeakDom,
    ar: Ref,
    br: Ref,
    path: String,
    map: &mut HashMap<Ref, Ref>,
    refs: &mut Vec<(String, Ref, Ref)>,
    issues: &mut Vec<String>,
) {
    map.insert(ar, br);
    let (Some(ai), Some(bi)) = (a.get_by_ref(ar), b.get_by_ref(br)) else { return };
    for (key, av) in &ai.properties {
        let at = format!("{path}.{key}");
        match (av, bi.properties.get(key)) {
            (_, None) => issues.push(format!("{at} ({:?}) is dropped", av.ty())),
            (Variant::Ref(x), Some(Variant::Ref(y))) => refs.push((at, *x, *y)),
            (_, Some(bv)) if !same(av, bv) => issues.push(format!("{at} ({:?}) changes", av.ty())),
            _ => {}
        }
        if issues.len() >= MAX_ISSUES {
            return;
        }
    }
    // Children in order, matched by class and name (b may have extra ones).
    let mut next = 0;
    for &ac in ai.children() {
        let Some(c) = a.get_by_ref(ac) else { continue };
        let found = bi.children()[next.min(bi.children().len())..].iter().position(|&bc| {
            b.get_by_ref(bc).is_some_and(|x| x.class == c.class && x.name == c.name)
        });
        let child_path = format!("{path}.{}", c.name);
        match found {
            Some(i) => {
                let bc = bi.children()[next + i];
                next += i + 1;
                walk(a, b, ac, bc, child_path, map, refs, issues);
            }
            None => issues.push(format!("{child_path} ({}) is dropped", c.class)),
        }
        if issues.len() >= MAX_ISSUES {
            return;
        }
    }
}

/// Equal values. Numbers may differ by float noise: the binary format
/// stores a rotation within ~1e-8 of axis-aligned as that exact rotation
/// (seen on Roblox's own R15 rig attachments), which loses nothing.
fn same(a: &Variant, b: &Variant) -> bool {
    use rbx_dom_weak::types::{CFrame, Vector3};
    const EPS: f32 = 1e-5;
    // (NaN is kept as NaN: Roblox stores unset mesh physics values that way.)
    let f = |x: f32, y: f32| (x - y).abs() <= EPS || (x.is_nan() && y.is_nan());
    let v3 = |a: &Vector3, b: &Vector3| f(a.x, b.x) && f(a.y, b.y) && f(a.z, b.z);
    let cf = |x: &CFrame, y: &CFrame| {
        v3(&x.position, &y.position)
            && v3(&x.orientation.x, &y.orientation.x)
            && v3(&x.orientation.y, &y.orientation.y)
            && v3(&x.orientation.z, &y.orientation.z)
    };
    if a == b {
        return true;
    }
    match (a, b) {
        (Variant::CFrame(x), Variant::CFrame(y)) => cf(x, y),
        (Variant::OptionalCFrame(Some(x)), Variant::OptionalCFrame(Some(y))) => cf(x, y),
        (Variant::Vector3(x), Variant::Vector3(y)) => v3(x, y),
        (Variant::Float32(x), Variant::Float32(y)) => f(*x, *y),
        (Variant::Float64(x), Variant::Float64(y)) => (x - y).abs() <= EPS as f64 || (x.is_nan() && y.is_nan()),
        // NaN inside other types: equal when they print the same.
        _ => format!("{a:?}") == format!("{b:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn place() -> WeakDom {
        let mut d = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = d.insert(d.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        let p = d.insert(ws, InstanceBuilder::new("Part").with_name("P").with_property("Transparency", 0.5f32));
        d.insert(ws, InstanceBuilder::new("ObjectValue").with_name("V").with_property("Value", p));
        d
    }

    #[test]
    fn identical_places_have_no_findings() {
        let mut issues = Vec::new();
        compare(&place(), &place(), &mut issues);
        assert!(issues.is_empty(), "{issues:?}");
    }

    #[test]
    fn dropped_property_instance_and_reference_are_found() {
        let a = place();
        let mut b = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = b.insert(b.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        b.insert(ws, InstanceBuilder::new("Part").with_name("P"));
        b.insert(ws, InstanceBuilder::new("ObjectValue").with_name("V").with_property("Value", Ref::none()));
        let mut issues = Vec::new();
        compare(&a, &b, &mut issues);
        assert!(issues.iter().any(|i| i.contains("P.Transparency") && i.contains("dropped")), "{issues:?}");
        assert!(issues.iter().any(|i| i.contains("V.Value") && i.contains("points")), "{issues:?}");
        let mut issues = Vec::new();
        compare(&a, &WeakDom::new(InstanceBuilder::new("DataModel")), &mut issues);
        assert!(issues.iter().any(|i| i.contains("game.Workspace (Workspace) is dropped")), "{issues:?}");
    }

    #[test]
    fn float_noise_is_not_a_loss_but_a_real_change_is() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        let rot = |e: f32| CFrame::new(Vector3::new(0.0, 0.6, 0.0), Matrix3::new(Vector3::new(1.0, e, 0.0), Vector3::new(-e, 1.0, 0.0), Vector3::new(0.0, 0.0, 1.0)));
        assert!(same(&Variant::CFrame(rot(7.9e-9)), &Variant::CFrame(rot(0.0))));
        assert!(!same(&Variant::CFrame(rot(0.01)), &Variant::CFrame(rot(0.0))));
        assert!(!same(&Variant::Float32(0.5), &Variant::Float32(0.6)));
        let nan = Vector3::new(f32::NAN, f32::NAN, f32::NAN);
        assert!(same(&Variant::Vector3(nan), &Variant::Vector3(nan)));
    }

    #[test]
    fn extra_services_in_the_saved_copy_are_fine() {
        let a = place();
        let mut b = place();
        b.insert(b.root_ref(), InstanceBuilder::new("Lighting").with_name("Lighting"));
        let mut issues = Vec::new();
        compare(&a, &b, &mut issues);
        assert!(issues.is_empty(), "{issues:?}");
    }
}
