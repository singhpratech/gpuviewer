//! The website's hero strip (docs/index.html) is real `gpuviewer demo` data written by
//! tools/site-hero.py: simulated hardware, the app's real narration engine. It must say
//! so, and every event on it must be gpuviewer's own wording with numbers that agree.
//! (Split out of packaging.rs, which sits at its line budget.)

use super::{between, matches_any, read, vram_numbers_agree, SHAPES};

#[test]
fn the_site_hero_is_real_demo_narration_labeled_simulated() {
    // The recorder strip is written by tools/site-hero.py from a real `gpuviewer demo`
    // recording: simulated hardware, the app's real narration engine. It must say so,
    // and every event on it must be gpuviewer's own wording with numbers that agree.
    let site = read("docs/index.html").replace("\r\n", "\n");
    assert!(
        site.contains("Simulated GPU from <code>gpuviewer demo</code>"),
        "the hero strip must say its GPU is simulated"
    );
    assert!(read("tools/site-hero.py").contains("history-demo.db"));
    for lie in [
        "actually happened",
        "because it is a recording",
        "class=\"live\"",
    ] {
        assert!(!site.contains(lie), "site still says {lie:?}");
    }
    let blob = between(&site, "window.HERO=", ";\n/* hero-data:end */");
    let hero: serde_json::Value = serde_json::from_str(blob).expect("hero data is JSON");
    let events: Vec<(u64, String, String, String, String)> = hero["e"]
        .as_array()
        .expect("hero events")
        .iter()
        .map(|e| {
            let s = |i: usize| e[i].as_str().unwrap().to_string();
            (e[0].as_u64().unwrap(), s(1), s(2), s(3), s(4))
        })
        .collect();
    assert!(events.len() >= 6, "{events:?}");
    assert!(
        !hero["s"].as_array().unwrap().is_empty(),
        "the strip has samples"
    );
    for (_, kind, conf, title, ev) in &events {
        let shape = SHAPES
            .iter()
            .find(|s| s.kind == kind.as_str())
            .unwrap_or_else(|| panic!("site event kind {kind:?} has no shape here"));
        assert!(
            matches_any(shape.title, title),
            "site {kind} title is not gpuviewer's wording: {title:?}"
        );
        assert!(
            matches_any(shape.evidence, ev),
            "site {kind} evidence is not gpuviewer's wording: {ev:?}"
        );
        let inferred = matches!(kind.as_str(), "idle_gap" | "vram_pressure");
        assert_eq!(
            conf,
            if inferred { "likely" } else { "fact" },
            "{kind} tier"
        );
        if kind == "vram_pressure" {
            vram_numbers_agree(title, ev).unwrap_or_else(|e| panic!("site: {e}"));
        }
        if kind == "idle_gap" {
            // The gap's own span (ms) is the duration both sentences state.
            let dur = between(title, "sat idle ", " while");
            assert_eq!(between(ev, " over ", " ("), dur, "{ev}");
            let (a, b) = between(ev, " (", " ms)").split_once("..").unwrap();
            let span_s = (b.parse::<u64>().unwrap() - a.parse::<u64>().unwrap()) / 1000;
            assert_eq!(format!("{span_s}s"), dur, "{ev}");
        }
    }
    // A throttle episode's stated length is the distance between its own two events.
    let mut open: Option<u64> = None;
    let mut episodes = 0;
    for (t, kind, _, title, _) in &events {
        match kind.as_str() {
            "throttle_start" => open = Some(*t),
            "throttle_end" => {
                if let Some(s) = open.take() {
                    let held = &title[title.find(" after ").unwrap() + " after ".len()..];
                    assert_eq!(held, format!("{}s", t - s), "{title}");
                    episodes += 1;
                }
            }
            _ => {}
        }
    }
    assert!(episodes >= 2, "only {episodes} throttle episodes checked");
    // The static (no-JS) read-back shows what was narrated just before the playhead.
    let opens = hero["opens"].as_u64().unwrap();
    let newest = events.iter().rev().find(|e| e.0 <= opens).unwrap();
    let story = between(&site, "id=\"r-story\">", "</div>\n");
    assert!(
        story.contains(&newest.3.replace('&', "&amp;")),
        "the read-back opens on {:?}: {story}",
        newest.3
    );
}
