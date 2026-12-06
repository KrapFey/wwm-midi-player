//! The skins (data/skins.json) the page renders: every skin ships a dark and a
//! light variant defining the same palette keys, and 16 note colors.

use serde_json::Value;

#[test]
fn every_skin_has_matching_dark_and_light_palettes() {
    let data: Value = serde_json::from_str(include_str!("../data/skins.json")).unwrap();
    let skins = data["skins"].as_object().unwrap();
    assert!(skins.contains_key(data["default"].as_str().unwrap()));
    let keys = |palette: &Value| {
        let mut k: Vec<String> = palette.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let reference = keys(&skins[data["default"].as_str().unwrap()]["palettes"]["dark"]);
    for (name, skin) in skins {
        for variant in ["dark", "light"] {
            assert_eq!(
                keys(&skin["palettes"][variant]),
                reference,
                "{name} {variant} palette keys"
            );
        }
        assert_eq!(
            skin["note_colors"].as_array().map(Vec::len),
            Some(16),
            "{name} note colors"
        );
        for color in skin["palettes"]["dark"].as_object().unwrap().values() {
            let c = color.as_str().unwrap();
            assert!(
                c.starts_with('#') && (c.len() == 7 || c.len() == 9),
                "{name}: {c} is not a hex color"
            );
        }
    }
}
