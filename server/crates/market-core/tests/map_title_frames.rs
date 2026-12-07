//! The minimap's title on real frames (a 1x window and two 2560x1440 recordings), read near
//! enough that the site's edit-distance match finds the map (see grind_runs::screen_map).

use market_core::reader::map::MapCache;
use market_core::reader::map_title::read_map_title;
use market_core::reader::RgbaBuf;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    file: String,
    frame: [usize; 2],
    w: usize,
    h: usize,
    scale: f64,
    street: String,
    name: String,
}

fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.to_lowercase().chars().collect(), b.to_lowercase().chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for j in 0..b.len() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(*ca != b[j])).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

fn share(a: &str, b: &str) -> f64 {
    distance(a, b) as f64 / a.chars().count().max(b.chars().count()) as f64
}

#[test]
fn titles_read_near_enough() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/status");
    let cases: Vec<Case> = serde_json::from_str(&std::fs::read_to_string(dir.join("titles.json")).unwrap()).unwrap();
    for c in cases {
        let rgb = std::fs::read(dir.join(&c.file)).unwrap();
        let mut img = RgbaBuf::filled(c.frame[0], c.frame[1], [10, 10, 10]);
        for y in 0..c.h {
            for x in 0..c.w {
                let i = (y * c.w + x) * 3;
                img.set(x, y, [rgb[i], rgb[i + 1], rgb[i + 2]]);
            }
        }
        let title = read_map_title(&img.view(), &mut MapCache::default(), c.scale)
            .unwrap_or_else(|| panic!("{}: no title", c.file));
        let total = share(&title.street, &c.street) + share(&title.name, &c.name);
        eprintln!("{}: {title:?} ({total:.2})", c.file);
        // The site takes a map whose street and name together are this near (and clearly nearest).
        assert!(total <= 0.75, "{}: {title:?}", c.file);
    }
}
