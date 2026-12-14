//! System messages over a light map (Rocky Road III: stone and sky about as bright as the
//! text), shared at 1x. The box is stored in colour (290x190 from game (1076, 466)) and pasted
//! into a dark frame: over such a map only the text's drop shadow tells it apart.

use market_core::reader::notices::read_notices;
use market_core::reader::status::Label;
use market_core::reader::RgbaBuf;

fn frame(file: &str) -> RgbaBuf {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/status");
    let rgb = std::fs::read(dir.join(file)).unwrap();
    let (w, h) = (290, 190);
    let mut img = RgbaBuf::filled(1366, 768, [8, 8, 8]);
    for y in 0..h {
        for x in 0..w {
            let p = &rgb[(y * w + x) * 3..];
            img.set(1076 + x, 466 + y, [p[0], p[1], p[2]]);
        }
    }
    img
}

const LABEL: Label = Label { x: 722, y: 736, scale: 1.0, score: 1.0 };

fn lines(file: &str) -> Vec<String> {
    read_notices(&frame(file).view(), LABEL).into_iter().map(|n| n.text).collect()
}

#[test]
fn reads_new_lines_over_stone() {
    assert_eq!(lines("notices-light-398.rgb"), ["You have gained mesos (+55)", "Pie Flour x1 earned. (Etc)"]);
}

#[test]
fn reads_new_lines_over_sandstone() {
    assert_eq!(lines("notices-light-724.rgb")[..2], ["You have gained mesos (+55)", "Pie Flour x1 earned. (Etc)"]);
}

/// Over flat white cloud (Remains <Tomb> IV) only the pixels right above the shadow are sure:
/// mesos and EXP lines are read against their known form.
#[test]
fn reads_known_lines_over_white_cloud() {
    let got = lines("notices-cloud-86.rgb");
    assert_eq!(got[..2], ["You have gained mesos (+147)", "You have gained mesos (+130)"]);
    assert!(got.contains(&"You received EXP (+390)".to_string()), "{got:?}");
}

#[test]
fn fading_messages_and_two_identical_pickups() {
    use market_core::reader::notices::NoticeTracker;
    let rows = read_notices(&frame("notices-fading.rgb").view(), LABEL);
    let expected = [
        "You have gained mesos (+146)", "You have gained mesos (+165)",
        "Horse Skull x1 earned. (Etc)", "Horse Skull x1 earned. (Etc)",
        "You have gained mesos (+143)", "You received EXP (+390)",
    ];
    let mut tracker = NoticeTracker::default();
    for _ in 0..30 {
        tracker.push(&[]);
    }
    assert_eq!(tracker.push(&rows), expected);
    assert!(tracker.push(&rows).is_empty());
}

#[test]
fn fresh_tray_confirms_rows_and_preserves_equal_amounts() {
    use market_core::reader::notices::Tray;
    let mut tray = Tray::default();
    let blank = RgbaBuf::filled(1366, 768, [8, 8, 8]);
    let first = frame("notices-stack.rgb");
    tray.push(&blank.view(), LABEL, 0.0);
    assert!(tray.push(&first.view(), LABEL, 100.0).unwrap().is_empty());
    assert_eq!(tray.push(&first.view(), LABEL, 200.0).unwrap(), [
        "You have gained mesos (+171)", "You have gained mesos (+171)", "Horse Skull x1 earned. (Etc)",
    ]);
    assert!(tray.push(&first.view(), LABEL, 300.0).unwrap().is_empty());
    assert!(tray.push(&blank.view(), LABEL, 400.0).unwrap().is_empty());
    assert!(tray.push(&first.view(), LABEL, 500.0).unwrap().is_empty());
}
