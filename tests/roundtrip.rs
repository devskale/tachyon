//! A small town built into a shard and searched: the whole way from a dump to an answer.
use tachyon::build::Builder;
use tachyon::search::Query;
use tachyon::world::World;
use tachyon::{dump, text};

const DUMP: &str = r#"{"type":"NominatimDumpFile","content":{"version":"0.1.0","generator":"test","data_timestamp":"2026-01-01T00:00:00+00:00","features":{"sorted_by_country":true}}}
{"type":"CountryInfo","content":[{"country_code":"at","name":{"name":"Österreich","name:en":"Austria"}},{"country_code":"gr","name":{"name":"Ελλάς","name:en":"Greece"}},{"country_code":"jp","name":{"name":"日本","name:en":"Japan"}}]}
{"type":"Place","content":[{"object_type":"N","object_id":1,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.7,"name":{"name":"Wien","name:en":"Vienna","name:fr":"Vienne","name:it":"Vienna"},"address":{"state":"Wien"},"country_code":"at","centroid":[16.3725,48.2083],"bbox":[16.18,48.32,16.58,48.11]}]}
{"type":"Place","content":[{"object_type":"W","object_id":2,"osm_key":"highway","osm_value":"pedestrian","address_type":"street","importance":0.3,"name":{"name":"Mariahilfer Straße"},"address":{"city":"Wien","suburb":"Mariahilf","neighbourhood":"Laimgrube","state":"Wien"},"postcode":"1060","country_code":"at","centroid":[16.3530,48.1985],"bbox":[16.34,48.20,16.36,48.19],"geometry":{"type":"LineString","coordinates":[[16.3400,48.1960],[16.3530,48.1985],[16.3600,48.2000]]}}]}
{"type":"Place","content":[{"object_type":"N","object_id":3,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"120","address":{"street":"Mariahilfer Straße","city":"Wien","suburb":"Mariahilf","state":"Wien"},"postcode":"1060","country_code":"at","centroid":[16.3401,48.1961]}]}
{"type":"Place","content":[{"object_type":"N","object_id":4,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"12-16","address":{"street":"Mariahilfer Straße","city":"Wien","suburb":"Mariahilf","state":"Wien"},"postcode":"1060","country_code":"at","centroid":[16.3571,48.1996]}]}
{"type":"Place","content":[{"object_type":"N","object_id":5,"osm_key":"amenity","osm_value":"pharmacy","address_type":"house","importance":0.1,"name":{"name":"Apotheke zum Löwen"},"housenumber":"3","address":{"street":"Thaliastraße","city":"Wien","suburb":"Ottakring","state":"Wien"},"postcode":"1160","country_code":"at","centroid":[16.3301,48.2121]}]}
{"type":"Place","content":[{"object_type":"W","object_id":6,"osm_key":"highway","osm_value":"secondary","address_type":"street","importance":0.2,"name":{"name":"Thaliastraße"},"address":{"city":"Wien","suburb":"Ottakring","state":"Wien"},"postcode":"1160","country_code":"at","centroid":[16.3250,48.2120]}]}
{"type":"Place","content":[{"object_type":"N","object_id":11,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"40","address":{"street":"Thaliastraße","city":"Wien","suburb":"Neulerchenfeld","state":"Wien"},"postcode":"1160","country_code":"at","centroid":[16.3330,48.2118]}]}
{"type":"Place","content":[{"object_type":"W","object_id":12,"osm_key":"highway","osm_value":"primary","address_type":"street","importance":0.3,"name":{"name":"Franz-Josefs-Kai"},"address":{"city":"Wien","suburb":"Innere Stadt","state":"Wien"},"postcode":"1010","country_code":"at","centroid":[16.3760,48.2125]}]}
{"type":"Place","content":[{"object_type":"W","object_id":13,"osm_key":"highway","osm_value":"pedestrian","address_type":"street","importance":0.3,"name":{"name":"Maria-Theresien-Straße"},"address":{"city":"Wien","suburb":"Alsergrund","state":"Wien"},"postcode":"1090","country_code":"at","centroid":[16.3640,48.2155]}]}
{"type":"Place","content":[{"object_type":"N","object_id":7,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.6,"name":{"name":"Graz"},"address":{"state":"Steiermark"},"country_code":"at","centroid":[15.4395,47.0707]}]}
{"type":"Place","content":[{"object_type":"N","object_id":8,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.7,"name":{"name":"Αθήνα","name:en":"Athens"},"address":{"state":"Αττική"},"country_code":"gr","centroid":[23.7275,37.9838]}]}
{"type":"Place","content":[{"object_type":"W","object_id":9,"osm_key":"highway","osm_value":"pedestrian","address_type":"street","importance":0.2,"name":{"name":"Ερμού"},"address":{"city":"Αθήνα","state":"Αττική"},"postcode":"105 63","country_code":"gr","centroid":[23.7300,37.9765]}]}
{"type":"Place","content":[{"object_type":"N","object_id":10,"osm_key":"man_made","osm_value":"tower","address_type":"house","importance":0.5,"name":{"name":"東京タワー","name:en":"Tokyo Tower"},"address":{"city":"港区","state":"東京都"},"country_code":"jp","centroid":[139.7454,35.6586]}]}
"#;

fn world(name: &str) -> World {
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut date = String::new();
    let mut countries = std::collections::BTreeMap::new();
    let mut builders: Vec<Builder> = Vec::new();
    dump::read(DUMP.as_bytes(), 2, |ev| match ev {
        dump::Event::Header(d) => date = d,
        dump::Event::Countries(c) => countries.extend(c),
        dump::Event::Place(p) => {
            if builders.last().is_none_or(|b| b.cc != p.cc) {
                let mut b = Builder::new(&p.cc, text::country_langs(&p.cc));
                b.countries.insert(p.cc.clone(), countries[&p.cc].clone());
                builders.push(b);
            }
            builders.last_mut().unwrap().add(&p);
        }
    })
    .unwrap();
    assert_eq!(date, "2026-01-01");
    for b in builders {
        let file = dir.join(format!("{}.idx", b.cc));
        b.finish(&file, "test").unwrap();
    }
    World::open(&dir).unwrap()
}

fn first(w: &World, q: &str, at: Option<(f64, f64)>) -> String {
    let p = Query { q: q.into(), lon: at.map(|a| a.0), lat: at.map(|a| a.1), limit: 5, bbox: None, typos: true, zoom: None };
    let hits = w.search(&p);
    let json: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "")).unwrap();
    let p = &json["features"][0]["properties"];
    [&p["name"], &p["street"], &p["housenumber"], &p["city"]].iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" ")
}

const WIEN: Option<(f64, f64)> = Some((16.37, 48.21));

#[test]
fn finds_places_streets_and_house_numbers() {
    let w = world("basic");
    assert_eq!(w.shards.len(), 3);
    assert_eq!(first(&w, "Wien", WIEN), "Wien");
    assert_eq!(first(&w, "Graz", WIEN), "Graz");
    assert_eq!(first(&w, "Mariahilfer Straße", WIEN), "Mariahilfer Straße Wien");
    assert_eq!(first(&w, "Mariahilfer Straße 120", WIEN), "Mariahilfer Straße 120 Wien");
}

#[test]
fn a_house_is_found_by_the_part_of_the_town_it_lies_in() {
    // the street's entry names Ottakring; this house names Neulerchenfeld
    let w = world("parts");
    assert_eq!(first(&w, "Thaliastraße 40, Neulerchenfeld", None), "Thaliastraße 40 Wien");
    assert_eq!(first(&w, "Thaliastraße 40, Wien", None), "Thaliastraße 40 Wien");
}

#[test]
fn forgives_how_people_type() {
    let w = world("typing");
    // written together, with ss, abbreviated, half typed, with a typo, by its sound
    for q in ["mariahilferstrasse", "Mariahilfer Str.", "mariahi", "Mariahilfer Strase", "Mariahlifer Straße"] {
        assert_eq!(first(&w, q, WIEN), "Mariahilfer Straße Wien", "{q}");
    }
    assert_eq!(first(&w, "Daliastraße", WIEN), "Thaliastraße Wien");
    // a number inside a range on the house
    assert_eq!(first(&w, "Mariahilfer Straße 14", WIEN), "Mariahilfer Straße 12-16 Wien");
}

#[test]
fn finds_objects_by_kind_and_street() {
    let w = world("kinds");
    assert!(first(&w, "Apotheke", WIEN).starts_with("Apotheke zum Löwen"));
    assert!(first(&w, "pharmacy", WIEN).starts_with("Apotheke zum Löwen"));
    assert!(first(&w, "Apotheke Thaliastraße", WIEN).starts_with("Apotheke zum Löwen"));
}

#[test]
fn reads_other_scripts() {
    let w = world("scripts");
    let athens = Some((23.73, 37.98));
    assert_eq!(first(&w, "Αθήνα", athens), "Αθήνα");
    assert_eq!(first(&w, "athina", athens), "Αθήνα");
    assert_eq!(first(&w, "Athens", athens), "Αθήνα");
    assert_eq!(first(&w, "ermou athina", athens), "Ερμού Αθήνα");
    let tokyo = Some((139.75, 35.66));
    assert!(first(&w, "東京タワー", tokyo).starts_with("東京タワー"));
    assert!(first(&w, "東京タ", tokyo).starts_with("東京タワー"));
    assert!(first(&w, "Tokyo Tower", tokyo).starts_with("東京タワー"));
}

#[test]
fn answers_what_is_at_a_point() {
    let w = world("reverse");
    let hits = w.reverse(16.3401, 48.1961, 1, 1.0);
    let json: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "en")).unwrap();
    let p = &json["features"][0]["properties"];
    assert_eq!(p["street"], "Mariahilfer Straße");
    assert_eq!(p["housenumber"], "120");
    assert_eq!(p["country"], "Austria");
    assert_eq!(p["countrycode"], "AT");
}

#[test]
fn walks_the_dictionary_as_it_gets_single_words() {
    let w = world("walk");
    for s in &w.shards {
        let dict = s.dict();
        let all: Vec<u32> = (0..dict.len).collect();
        // every word, every other word, and a few far apart
        for ids in [all.clone(), all.iter().copied().step_by(2).collect(), all.iter().copied().step_by(7).collect()] {
            let mut got = Vec::new();
            let mut buf = String::new();
            dict.walk(&ids, &mut buf, |i, t| got.push((i, t.to_string())));
            let want: Vec<(u32, String)> = ids.iter().map(|&i| (i, dict.string(i))).collect();
            assert_eq!(got, want);
        }
    }
}

#[test]
fn opening_again_keeps_the_shards_whose_files_are_the_same() {
    let w = world("keep");
    let dir = std::path::PathBuf::from(&w.source);
    let again = World::open_keeping(&dir, Some(&w)).unwrap();
    assert_eq!(again.shards.len(), w.shards.len());
    assert!(again.shards.iter().all(|s| w.shards.iter().any(|o| std::sync::Arc::ptr_eq(o, s))));
    // a shard replaced by a copy (a new inode) is opened anew, the others are kept
    let at = dir.join("at.idx");
    let copy = dir.join("at.idx.new");
    std::fs::copy(&at, &copy).unwrap();
    std::fs::rename(&copy, &at).unwrap();
    let third = World::open_keeping(&dir, Some(&again)).unwrap();
    let kept = third.shards.iter().filter(|s| again.shards.iter().any(|o| std::sync::Arc::ptr_eq(o, s))).count();
    assert_eq!(kept, w.shards.len() - 1);
    // and a shard warms within its budget
    let mut budget = 1 << 30;
    let n = third.shards[0].warm(0, &mut budget);
    assert!(n > 0 && budget == (1 << 30) - n);
    let mut none = 0;
    assert_eq!(third.shards[0].warm(1, &mut none), 0);
}

#[test]
fn writes_the_same_json_as_the_tree_did() {
    let w = world("json");
    for q in ["Wien", "Mariahilfer Straße 120", "Mariahilfer Straße 14", "Apotheke", "Αθήνα", "東京タワー", "Graz", "Thaliastraße 3"] {
        for at in [WIEN, None] {
            let p = Query { q: q.into(), lon: at.map(|a| a.0), lat: at.map(|a| a.1), limit: 10, bbox: None, typos: true, zoom: None };
            let hits = w.search(&p);
            for lang in ["", "en", "de"] {
                assert_eq!(w.photon_json(&hits, lang), w.photon_json_tree(&hits, lang), "{q} {lang}");
            }
        }
    }
    for (lon, lat) in [(16.3401, 48.1961), (23.73, 37.98)] {
        let hits = w.reverse(lon, lat, 5, 1.0);
        assert_eq!(w.photon_json(&hits, "en"), w.photon_json_tree(&hits, "en"));
    }
}

#[test]
fn multilang_locality_filter_and_reverse_street_lines() {
    let w = world("v3");
    // translated names: fr and it
    let p = Query { q: "Wien".into(), lon: WIEN.map(|a| a.0), lat: WIEN.map(|a| a.1), limit: 3, bbox: None, typos: true, zoom: None };
    let hits = w.search(&p);
    let fr: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "fr")).unwrap();
    assert_eq!(fr["features"][0]["properties"]["name"], "Vienne");
    let it: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "it")).unwrap();
    assert_eq!(it["features"][0]["properties"]["name"], "Vienna");
    assert_eq!(w.photon_json(&hits, "fr"), w.photon_json_tree(&hits, "fr"));
    // locality indexed in adm_words
    assert_eq!(first(&w, "Mariahilfer Straße, Laimgrube", None), "Mariahilfer Straße Wien");
    // >32 numbers in query does not panic
    let many_nums = (1..=40).map(|n| n.to_string()).collect::<Vec<_>>().join(" ");
    let q = Query { q: format!("Mariahilfer Straße {many_nums}"), lon: None, lat: None, limit: 5, bbox: None, typos: true, zoom: None };
    let _ = w.search(&q);
    // highway:!footway filter semantics
    let f = tachyon::world::Filter::parse(&["highway:!footway"], &[]);
    assert_eq!(f.include, vec![(Some("highway".into()), None)]);
    assert_eq!(f.exclude, vec![(Some("highway".into()), Some("footway".into()))]);
    // reverse finds street along its polyline far from its centroid (16.3530 -> 16.3450)
    let rev = w.reverse(16.3450, 48.1970, 3, 1.0);
    let rj: serde_json::Value = serde_json::from_str(&w.photon_json(&rev, "")).unwrap();
    assert_eq!(rj["features"][0]["properties"]["name"], "Mariahilfer Straße");
    assert!(rev[0].score < 30.0, "polyline distance should be < 30 m, got {}", rev[0].score);
    // WordBloom: every indexed word and 3-char prefix passes, unknown words are filtered out
    let at = w.shards.iter().find(|s| s.meta.cc == "at").unwrap();
    assert!(at.may_have_word("mariahilfer"));
    assert!(at.may_have_prefix("mar"));
    assert!(at.may_have_word("wien"));
    assert!(!at.may_have_word("zzzzunknownwordxyz123"));
}

#[test]
fn hyphenated_streets_typed_without_hyphens() {
    let w = world("hyphens");
    for q in ["Franz-Josefs-Kai", "Franz Josefs Kai", "Franz Josefskai", "Franz Josefskai Wien"] {
        assert_eq!(first(&w, q, None), "Franz-Josefs-Kai Wien", "{q}");
    }
    for q in [
        "Maria-Theresien-Straße",
        "Maria Theresien Straße",
        "Maria Theresienstraße",
        "Maria Theresienstraße Wien",
        "Maria Theresienstr",
        "Mariatheresienstraße",
    ] {
        assert_eq!(first(&w, q, None), "Maria-Theresien-Straße Wien", "{q}");
    }
}

#[test]
fn english_abbreviated_street_directionals() {
    let us_dump = r#"{"type":"NominatimDumpFile","content":{"version":"0.1.0","generator":"test","data_timestamp":"2026-01-01T00:00:00+00:00","features":{"sorted_by_country":true}}}
{"type":"CountryInfo","content":[{"country_code":"us","name":{"name":"United States"}}]}
{"type":"Place","content":[{"object_type":"N","object_id":101,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.6,"name":{"name":"Salt Lake City"},"address":{"state":"Utah"},"country_code":"us","centroid":[-111.891,40.7608]}]}
{"type":"Place","content":[{"object_type":"W","object_id":102,"osm_key":"highway","osm_value":"secondary","address_type":"street","importance":0.35,"name":{"name":"South State Street"},"address":{"city":"Salt Lake City","state":"Utah"},"postcode":"84111","country_code":"us","centroid":[-111.888,40.761]}]}
{"type":"Place","content":[{"object_type":"N","object_id":103,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"350","address":{"street":"South State Street","city":"Salt Lake City","state":"Utah"},"postcode":"84111","country_code":"us","centroid":[-111.888,40.761]}]}
{"type":"Place","content":[{"object_type":"W","object_id":104,"osm_key":"highway","osm_value":"secondary","address_type":"street","importance":0.30,"name":{"name":"North State Street"},"address":{"city":"Salt Lake City","state":"Utah"},"postcode":"84103","country_code":"us","centroid":[-111.888,40.777]}]}
{"type":"Place","content":[{"object_type":"N","object_id":105,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"350","address":{"street":"North State Street","city":"Salt Lake City","state":"Utah"},"postcode":"84103","country_code":"us","centroid":[-111.888,40.777]}]}
{"type":"Place","content":[{"object_type":"N","object_id":106,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.6,"name":{"name":"Portland"},"address":{"state":"Oregon"},"country_code":"us","centroid":[-122.6765,45.5231]}]}
{"type":"Place","content":[{"object_type":"W","object_id":107,"osm_key":"highway","osm_value":"secondary","address_type":"street","importance":0.30,"name":{"name":"Southwest Glisan Street"},"address":{"city":"Portland","state":"Oregon"},"postcode":"97209","country_code":"us","centroid":[-122.675,45.526]}]}
{"type":"Place","content":[{"object_type":"N","object_id":108,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"350","address":{"street":"Southwest Glisan Street","city":"Portland","state":"Oregon"},"postcode":"97209","country_code":"us","centroid":[-122.675,45.526]}]}
{"type":"Place","content":[{"object_type":"W","object_id":109,"osm_key":"highway","osm_value":"secondary","address_type":"street","importance":0.25,"name":{"name":"Northwest Glisan Street"},"address":{"city":"Portland","state":"Oregon"},"postcode":"97209","country_code":"us","centroid":[-122.675,45.527]}]}
{"type":"Place","content":[{"object_type":"N","object_id":110,"osm_key":"place","osm_value":"house","address_type":"house","importance":0.0,"housenumber":"350","address":{"street":"Northwest Glisan Street","city":"Portland","state":"Oregon"},"postcode":"97209","country_code":"us","centroid":[-122.675,45.527]}]}
{"type":"Place","content":[{"object_type":"W","object_id":111,"osm_key":"highway","osm_value":"residential","address_type":"street","importance":0.30,"name":{"name":"Avenue N"},"address":{"city":"Brooklyn","state":"New York"},"postcode":"11230","country_code":"us","centroid":[-73.95,40.62]}]}
{"type":"Place","content":[{"object_type":"W","object_id":112,"osm_key":"highway","osm_value":"residential","address_type":"street","importance":0.30,"name":{"name":"North Avenue"},"address":{"city":"Brooklyn","state":"New York"},"postcode":"11230","country_code":"us","centroid":[-73.95,40.63]}]}
"#;
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-us-dir", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut countries = std::collections::BTreeMap::new();
    let mut b = Builder::new("us", text::country_langs("us"));
    dump::read(us_dump.as_bytes(), 2, |ev| match ev {
        dump::Event::Header(_) => {}
        dump::Event::Countries(c) => countries.extend(c),
        dump::Event::Place(p) => {
            b.countries.entry(p.cc.clone()).or_insert_with(|| countries[&p.cc].clone());
            b.add(&p);
        }
    })
    .unwrap();
    b.finish(&dir.join("us.idx"), "test").unwrap();
    let w = World::open(&dir).unwrap();
    for q in [
        "350 N State St Salt Lake City",
        "Salt Lake City, 350 N State St",
        "350 N. State St Salt Lake City",
        "350 State St N Salt Lake City",
        "350 North State St Salt Lake City",
    ] {
        assert_eq!(first(&w, q, None), "North State Street 350 Salt Lake City", "{q}");
    }
    assert_eq!(first(&w, "N State St Salt Lake City", None), "North State Street Salt Lake City");
    for q in ["350 NW Glisan St Portland", "350 Northwest Glisan St Portland"] {
        assert_eq!(first(&w, q, None), "Northwest Glisan Street 350 Portland", "{q}");
    }
    // Literal single-letter street names still beat expanded directionals
    assert_eq!(first(&w, "Avenue N Brooklyn", None), "Avenue N Brooklyn");
    // Reverse with limit >= 3 returns multiple adjacent houses on the same street
    let w_at = world("rev-multi");
    let rev = w_at.reverse(16.3485, 48.1978, 5, 2.0);
    let rj: serde_json::Value = serde_json::from_str(&w_at.photon_json(&rev, "")).unwrap();
    let nums: Vec<&str> = rj["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["properties"]["housenumber"].as_str())
        .collect();
    assert!(nums.contains(&"120") && nums.contains(&"12-16"), "expected both houses on street, got {nums:?}");
}

#[test]
fn translated_place_ranking_and_localized_admin_fields() {
    let dump = r#"{"type":"NominatimDumpFile","content":{"version":"0.1.0","generator":"test","data_timestamp":"2026-01-01T00:00:00+00:00","features":{"sorted_by_country":true}}}
{"type":"CountryInfo","content":[{"country_code":"gr","name":{"name":"Ελλάς","name:en":"Greece"}},{"country_code":"it","name":{"name":"Italia","name:en":"Italy"}},{"country_code":"us","name":{"name":"United States","name:en":"United States"}}]}
{"type":"Place","content":[{"object_type":"N","object_id":1,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.85,"name":{"name":"Αθήνα","name:en":"Athens","name:de":"Athen"},"address":{"state":"Αποκεντρωμένη Διοίκηση Αττικής","state:en":"Attica","state:de":"Attika"},"country_code":"gr","centroid":[23.7275,37.9838]}]}
{"type":"Place","content":[{"object_type":"W","object_id":2,"osm_key":"highway","osm_value":"pedestrian","address_type":"street","importance":0.2,"name":{"name":"Ερμού","name:en":"Ermou"},"address":{"city":"Αθήνα","city:en":"Athens","state":"Αποκεντρωμένη Διοίκηση Αττικής","state:en":"Attica"},"country_code":"gr","centroid":[23.7300,37.9765]}]}
{"type":"Place","content":[{"object_type":"N","object_id":3,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.85,"name":{"name":"Roma","name:en":"Rome","name:de":"Rom"},"address":{"state":"Lazio","state:en":"Lazio","state:de":"Latium"},"country_code":"it","centroid":[12.4964,41.9028]}]}
{"type":"Place","content":[{"object_type":"N","object_id":4,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.50,"name":{"name":"Rome"},"address":{"state":"Georgia"},"country_code":"us","centroid":[-85.1647,34.2570]}]}
{"type":"Place","content":[{"object_type":"N","object_id":5,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.50,"name":{"name":"Athens"},"address":{"state":"Georgia"},"country_code":"us","centroid":[-83.3576,33.9519]}]}
"#;
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-i10", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut countries = std::collections::BTreeMap::new();
    let mut builders: Vec<Builder> = Vec::new();
    dump::read(dump.as_bytes(), 2, |ev| match ev {
        dump::Event::Header(_) => {}
        dump::Event::Countries(c) => countries.extend(c),
        dump::Event::Place(p) => {
            if builders.last().is_none_or(|b| b.cc != p.cc) {
                let mut b = Builder::new(&p.cc, text::country_langs(&p.cc));
                b.countries.insert(p.cc.clone(), countries[&p.cc].clone());
                builders.push(b);
            }
            builders.last_mut().unwrap().add(&p);
        }
    })
    .unwrap();
    for b in builders {
        let file = dir.join(format!("{}.idx", b.cc));
        b.finish(&file, "test").unwrap();
    }
    let w = World::open(&dir).unwrap();
    // Issue #10 part 1: major European cities beat smaller US namesakes when queried by English/German name
    let top_en = |q: &str| {
        let p = Query { q: q.into(), lon: None, lat: None, limit: 5, bbox: None, typos: true, zoom: None };
        let hits = w.search(&p);
        assert_eq!(w.photon_json(&hits, "en"), w.photon_json_tree(&hits, "en"));
        assert_eq!(w.photon_json(&hits, "de"), w.photon_json_tree(&hits, "de"));
        let j: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "en")).unwrap();
        j["features"][0]["properties"].clone()
    };
    let rome = top_en("Rome");
    assert_eq!(rome["countrycode"], "IT");
    assert_eq!(rome["name"], "Rome");
    let athens = top_en("Athens");
    assert_eq!(athens["countrycode"], "GR");
    assert_eq!(athens["name"], "Athens");
    // Issue #10 part 2: state and city are localized when lang=en or lang=de is requested
    assert_eq!(athens["state"], "Attica");
    let ermou = top_en("Ermou Athens");
    assert_eq!(ermou["city"], "Athens");
    assert_eq!(ermou["state"], "Attica");
    let p = Query { q: "Athen".into(), lon: None, lat: None, limit: 3, bbox: None, typos: true, zoom: None };
    let hits = w.search(&p);
    let de: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "de")).unwrap();
    assert_eq!(de["features"][0]["properties"]["name"], "Athen");
    assert_eq!(de["features"][0]["properties"]["state"], "Attika");
    let local: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "")).unwrap();
    assert_eq!(local["features"][0]["properties"]["state"], "Αποκεντρωμένη Διοίκηση Αττικής");
    // Outlier admin translation on a single border object must not poison the shared adm tuple
    let mut de_b = Builder::new("de", text::country_langs("de"));
    for i in 0..5 {
        de_b.add(&tachyon::build::Place {
            kind: tachyon::build::Kind::Street,
            key: "highway".into(),
            value: "residential".into(),
            names: vec![format!("Testweg {i}")],
            postcode: "85737".into(),
            city: "Ismaning".into(),
            state: "Bayern".into(),
            cc: "de".into(),
            lon: 11.67 + i as f64 * 0.001,
            lat: 48.22,
            importance: 0.2,
            adm_langs: vec![
                (0, 1, if i == 0 { "Unterföhring".into() } else { "Ismaning".into() }),
                (3, 0, "Bavaria".into()),
            ],
            ..Default::default()
        });
    }
    let de_path = dir.join("de-consensus.idx");
    de_b.finish(&de_path, "test").unwrap();
    let w_de = World::open(&de_path).unwrap();
    let hits = w_de.search(&Query { q: "Testweg 1 Ismaning".into(), lon: None, lat: None, limit: 1, bbox: None, typos: true, zoom: None });
    let j_de: serde_json::Value = serde_json::from_str(&w_de.photon_json(&hits, "de")).unwrap();
    let j_en: serde_json::Value = serde_json::from_str(&w_de.photon_json(&hits, "en")).unwrap();
    assert_eq!(j_de["features"][0]["properties"]["city"], "Ismaning");
    assert_eq!(j_en["features"][0]["properties"]["state"], "Bavaria");
}

#[test]
fn register_build_is_byte_reproducible() {
    let build_once = |tag: &str| -> Vec<u8> {
        let path = std::env::temp_dir().join(format!("tachyon-test-{}-repro-{tag}.idx", std::process::id()));
        let mut b = Builder::new("at", text::country_langs("at"));
        for k in 0..8u32 {
            b.add_register_street(tachyon::build::RegisterStreet {
                names: vec![format!("Testgasse {k}")],
                postcode: format!("101{k}"),
                city: "Wien".into(),
                district: String::new(),
                cc: "at".into(),
                numbers: vec![("1".into(), 16.37 + k as f64 * 0.001, 48.21)],
            });
            b.add(&tachyon::build::Place {
                kind: tachyon::build::Kind::House,
                street: format!("Testgasse {k}"),
                housenumber: "1".into(),
                postcode: format!("101{k}"),
                city: "Wien".into(),
                district: format!("Bezirk {k}"),
                county: "Wien".into(),
                state: "Wien".into(),
                cc: "at".into(),
                lon: 16.37 + k as f64 * 0.001,
                lat: 48.21,
                ..Default::default()
            });
        }
        b.finish(&path, "2026-01-01").unwrap();
        std::fs::read(&path).unwrap()
    };
    assert_eq!(build_once("a"), build_once("b"));
}

#[test]
fn house_preserves_postcode_when_street_spans_postcodes() {
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-house-pc", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = Builder::new("ch", text::country_langs("ch"));
    // Street segment arrives with a minority/PO-box postcode (8021), while most houses have 8001 and one has 8021.
    b.add(&tachyon::build::Place {
        kind: tachyon::build::Kind::Street,
        key: "highway".into(),
        value: "pedestrian".into(),
        names: vec!["Bahnhofstrasse".into()],
        postcode: "8021".into(),
        city: "Zürich".into(),
        district: "Altstadt".into(),
        state: "Zürich".into(),
        cc: "ch".into(),
        lon: 8.539,
        lat: 47.372,
        importance: 0.25,
        osm_type: b'W',
        osm_id: 1,
        ..Default::default()
    });
    for (hn, pc, lon) in [("17", "8001", 8.5387), ("19", "8001", 8.5388), ("99", "8021", 8.5391)] {
        b.add(&tachyon::build::Place {
            kind: tachyon::build::Kind::House,
            street: "Bahnhofstrasse".into(),
            housenumber: hn.into(),
            postcode: pc.into(),
            city: "Zürich".into(),
            district: "Altstadt".into(),
            state: "Zürich".into(),
            cc: "ch".into(),
            lon,
            lat: 47.372,
            ..Default::default()
        });
    }
    b.finish(&dir.join("ch.idx"), "test").unwrap();
    let w = World::open(&dir).unwrap();
    let top_pc = |q: &str| -> (String, String) {
        let p = Query { q: q.into(), lon: None, lat: None, limit: 3, bbox: None, typos: true, zoom: None };
        let hits = w.search(&p);
        let j: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "de")).unwrap();
        let props = &j["features"][0]["properties"];
        (props["housenumber"].as_str().unwrap_or("").into(), props["postcode"].as_str().unwrap_or("").into())
    };
    assert_eq!(top_pc("bahnhofstrasse 17 8001 zurich"), ("17".into(), "8001".into()));
    assert_eq!(top_pc("bahnhofstrasse 99 8021 zurich"), ("99".into(), "8021".into()));
    assert_eq!(top_pc("bahnhofstrasse 17 zurich"), ("17".into(), "8001".into()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn multi_shard_typo_lookup_without_map_position() {
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-multishard-typo", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut ch = Builder::new("ch", text::country_langs("ch"));
    ch.add(&tachyon::build::Place {
        kind: tachyon::build::Kind::Place,
        key: "place".into(),
        value: "city".into(),
        names: vec!["Lausanne".into()],
        state: "Vaud".into(),
        cc: "ch".into(),
        lon: 6.6327,
        lat: 46.5218,
        importance: 0.7,
        osm_type: b'R',
        osm_id: 1685018,
        atype: "city".into(),
        ..Default::default()
    });
    ch.finish(&dir.join("ch.idx"), "test").unwrap();
    let mut li = Builder::new("li", text::country_langs("li"));
    li.add(&tachyon::build::Place {
        kind: tachyon::build::Kind::Place,
        key: "place".into(),
        value: "town".into(),
        names: vec!["Vaduz".into()],
        cc: "li".into(),
        lon: 9.5209,
        lat: 47.1410,
        importance: 0.6,
        osm_type: b'R',
        osm_id: 1155956,
        atype: "city".into(),
        ..Default::default()
    });
    li.finish(&dir.join("li.idx"), "test").unwrap();

    let w = World::open(&dir).unwrap();
    // Exact query still routes only to the matching shard
    let (hits_exact, asked_exact) = w.search_traced(&Query {
        q: "lausanne".into(),
        lon: None,
        lat: None,
        limit: 1,
        bbox: None,
        typos: true,
        zoom: None,
    });
    assert_eq!(hits_exact.len(), 1);
    assert_eq!(asked_exact.len(), 1);
    assert_eq!(w.shards[asked_exact[0]].meta.cc, "ch");

    // Typo query without map position (no bbox and with bbox) still finds Lausanne
    for bbox in [None, Some([6.02, 45.77, 10.44, 47.83])] {
        let hits = w.search(&Query {
            q: "lausanme".into(),
            lon: None,
            lat: None,
            limit: 1,
            bbox,
            typos: true,
            zoom: None,
        });
        assert!(!hits.is_empty(), "expected typo hit for bbox={bbox:?}");
        let j: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "fr")).unwrap();
        assert_eq!(j["features"][0]["properties"]["name"], "Lausanne");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reverse_filtered_layer_street_not_crowded_out_by_houses() {
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-rev-filter", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = Builder::new("at", text::country_langs("at"));
    let (lon0, lat0) = (16.41362, 48.17258);
    // 30 streets with 10 houses each (300 houses total > old 200 pre-filter pool) plus 1 cafe POI
    for s in 0..30u32 {
        let slon = lon0 + (s as f64) * 0.00012;
        let slat = lat0 + ((s % 5) as f64) * 0.00010;
        let name = format!("Testgasse {s}");
        b.add(&tachyon::build::Place {
            kind: tachyon::build::Kind::Street,
            key: "highway".into(),
            value: "residential".into(),
            names: vec![name.clone()],
            postcode: "1110".into(),
            city: "Wien".into(),
            cc: "at".into(),
            lon: slon,
            lat: slat,
            importance: 0.2,
            osm_type: b'W',
            osm_id: 1000 + s as u64,
            ..Default::default()
        });
        for h in 1..=10u32 {
            b.add(&tachyon::build::Place {
                kind: tachyon::build::Kind::House,
                street: name.clone(),
                housenumber: h.to_string(),
                postcode: "1110".into(),
                city: "Wien".into(),
                cc: "at".into(),
                lon: slon + (h as f64) * 0.00001,
                lat: slat,
                ..Default::default()
            });
        }
    }
    b.add(&tachyon::build::Place {
        kind: tachyon::build::Kind::Poi,
        key: "amenity".into(),
        value: "cafe".into(),
        names: vec!["Kaffee Simmering".into()],
        postcode: "1110".into(),
        city: "Wien".into(),
        cc: "at".into(),
        lon: lon0 + 0.0025,
        lat: lat0 + 0.0010,
        importance: 0.1,
        osm_type: b'N',
        osm_id: 9999,
        ..Default::default()
    });
    b.finish(&dir.join("at.idx"), "test").unwrap();
    let w = World::open(&dir).unwrap();

    let f_street = tachyon::world::Filter::parse(&[], &["street"]);
    let streets = w.reverse_filtered(lon0, lat0, 50, 0.5, Some(&f_street));
    assert_eq!(streets.len(), 30);
    assert!(streets.iter().all(|h| w.keeps(&f_street, h)));

    let f_house = tachyon::world::Filter::parse(&[], &["house"]);
    let houses = w.reverse_filtered(lon0, lat0, 20, 0.5, Some(&f_house));
    assert_eq!(houses.len(), 20);
    assert!(houses.iter().all(|h| w.keeps(&f_house, h)));

    let f_cafe = tachyon::world::Filter::parse(&["amenity:cafe"], &[]);
    let cafes = w.reverse_filtered(lon0, lat0, 10, 0.5, Some(&f_cafe));
    assert_eq!(cafes.len(), 1);
    let j: serde_json::Value = serde_json::from_str(&w.photon_json(&cafes, "de")).unwrap();
    assert_eq!(j["features"][0]["properties"]["name"], "Kaffee Simmering");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn poi_preserves_address_type_and_layer_filter() {
    let sample = r#"{"type":"NominatimDumpFile","content":{"data_timestamp":"2026-11-29T00:00:00Z"}}
{"type":"CountryInfo","content":{"li":{"name":"Liechtenstein","en":"Liechtenstein","de":"Liechtenstein"}}}
{"type":"Place","content":[{"object_type":"R","object_id":1,"osm_key":"place","osm_value":"city","address_type":"city","importance":0.45,"name":{"name":"Vaduz"},"country_code":"li","centroid":[9.5215,47.1415]}]}
{"type":"Place","content":[{"object_type":"N","object_id":2,"osm_key":"place","osm_value":"postcode","address_type":"other","importance":0.12,"name":{"name":"9490"},"address":{"city":"Vaduz"},"country_code":"li","centroid":[9.5220,47.1410]}]}
{"type":"Place","content":[{"object_type":"W","object_id":3,"osm_key":"place","osm_value":"square","address_type":"locality","importance":0.10,"name":{"name":"Peter-Kaiser-Platz"},"address":{"city":"Vaduz"},"country_code":"li","centroid":[9.5222,47.1412]}]}
{"type":"Place","content":[{"object_type":"N","object_id":4,"osm_key":"amenity","osm_value":"cafe","address_type":"house","importance":0.10,"name":{"name":"Café Vaduz"},"address":{"street":"Städtle","city":"Vaduz"},"housenumber":"10","postcode":"9490","country_code":"li","centroid":[9.5221,47.1411]}]}
{"type":"Place","content":[{"object_type":"N","object_id":5,"osm_key":"shop","osm_value":"bakery","importance":0.08,"name":{"name":"Bäckerei Vaduz"},"address":{"street":"Städtle","city":"Vaduz"},"postcode":"9490","country_code":"li","centroid":[9.5223,47.1413]}]}
"#;
    let dir = std::env::temp_dir().join(format!("tachyon-test-atype-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = Builder::new("li", 0);
    dump::read(std::io::Cursor::new(sample), 1, |ev| match ev {
        dump::Event::Header(d) => b.data_date = d,
        dump::Event::Countries(c) => b.countries = c,
        dump::Event::Place(p) => b.add(&p),
    })
    .unwrap();
    b.finish(&dir.join("li.idx"), "test").unwrap();

    let w = World::open(&dir).unwrap();
    let hits = w.search(&Query { q: "9490".into(), limit: 10, ..Default::default() });
    let f_pc_other = tachyon::world::Filter::parse(&["place:postcode"], &["other"]);
    let f_pc_house = tachyon::world::Filter::parse(&["place:postcode"], &["house"]);
    let other_hits: Vec<_> = hits.iter().copied().filter(|h| w.keeps(&f_pc_other, h)).collect();
    let house_hits: Vec<_> = hits.iter().copied().filter(|h| w.keeps(&f_pc_house, h)).collect();
    assert_eq!(other_hits.len(), 1);
    assert!(house_hits.is_empty());
    assert_eq!(w.photon_json(&other_hits, "de"), w.photon_json_tree(&other_hits, "de"));
    let j: serde_json::Value = serde_json::from_str(&w.photon_json(&other_hits, "de")).unwrap();
    assert_eq!(j["features"][0]["properties"]["name"], "9490");
    assert_eq!(j["features"][0]["properties"]["type"], "other");
    assert_eq!(j["features"][0]["properties"]["osm_key"], "place");
    assert_eq!(j["features"][0]["properties"]["osm_value"], "postcode");

    // Reverse layer filtering respects POI address_type as well
    let rev_other = w.reverse_filtered(9.5220, 47.1410, 10, 0.5, Some(&f_pc_other));
    assert_eq!(rev_other.len(), 1);
    assert!(w.reverse_filtered(9.5220, 47.1410, 10, 0.5, Some(&f_pc_house)).is_empty());

    let f_loc = tachyon::world::Filter::parse(&[], &["locality"]);
    let rev_loc = w.reverse_filtered(9.5220, 47.1410, 10, 0.5, Some(&f_loc));
    assert_eq!(rev_loc.len(), 1);
    let jl: serde_json::Value = serde_json::from_str(&w.photon_json(&rev_loc, "de")).unwrap();
    assert_eq!(jl["features"][0]["properties"]["name"], "Peter-Kaiser-Platz");
    assert_eq!(jl["features"][0]["properties"]["type"], "locality");

    // Normal POI with address_type=house and POI without address_type both remain layer=house
    let f_house = tachyon::world::Filter::parse(&[], &["house"]);
    let rev_house = w.reverse_filtered(9.5220, 47.1410, 10, 0.5, Some(&f_house));
    let house_names: Vec<String> = serde_json::from_str::<serde_json::Value>(&w.photon_json(&rev_house, "de")).unwrap()["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["properties"]["name"].as_str().map(str::to_string))
        .collect();
    assert!(house_names.contains(&"Café Vaduz".to_string()));
    assert!(house_names.contains(&"Bäckerei Vaduz".to_string()));
    assert!(!house_names.contains(&"9490".to_string()));
    assert!(!house_names.contains(&"Peter-Kaiser-Platz".to_string()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn numeric_postcode_prefix_autocomplete_across_shards() {
    let sample_ch = r#"{"type":"NominatimDumpFile","content":{"data_timestamp":"2026-11-29T00:00:00Z"}}
{"type":"CountryInfo","content":{"ch":{"name":"Schweiz","en":"Switzerland","de":"Schweiz"}}}
{"type":"Place","content":[{"object_type":"N","object_id":10,"osm_key":"place","osm_value":"postcode","address_type":"other","importance":0.12,"name":{"name":"8001"},"address":{"city":"Zürich"},"country_code":"ch","centroid":[8.5417,47.3769]}]}
{"type":"Place","content":[{"object_type":"N","object_id":11,"osm_key":"place","osm_value":"postcode","address_type":"other","importance":0.12,"name":{"name":"8002"},"address":{"city":"Zürich"},"country_code":"ch","centroid":[8.5320,47.3660]}]}
{"type":"Place","content":[{"object_type":"N","object_id":12,"osm_key":"place","osm_value":"postcode","address_type":"other","importance":0.12,"name":{"name":"8004"},"address":{"city":"Zürich"},"country_code":"ch","centroid":[8.5240,47.3750]}]}
"#;
    let sample_li = r#"{"type":"NominatimDumpFile","content":{"data_timestamp":"2026-11-29T00:00:00Z"}}
{"type":"CountryInfo","content":{"li":{"name":"Liechtenstein","en":"Liechtenstein","de":"Liechtenstein"}}}
{"type":"Place","content":[{"object_type":"N","object_id":20,"osm_key":"place","osm_value":"postcode","address_type":"other","importance":0.12,"name":{"name":"9490"},"address":{"city":"Vaduz"},"country_code":"li","centroid":[9.5220,47.1410]}]}
{"type":"Place","content":[{"object_type":"N","object_id":21,"osm_key":"place","osm_value":"postcode","address_type":"other","importance":0.12,"name":{"name":"9494"},"address":{"city":"Schaan"},"country_code":"li","centroid":[9.5100,47.1660]}]}
"#;
    let dir = std::env::temp_dir().join(format!("tachyon-test-pc-pfx-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (cc, raw) in [("ch", sample_ch), ("li", sample_li)] {
        let mut b = Builder::new(cc, 0);
        dump::read(std::io::Cursor::new(raw), 1, |ev| match ev {
            dump::Event::Header(d) => b.data_date = d,
            dump::Event::Countries(c) => b.countries = c,
            dump::Event::Place(p) => b.add(&p),
        })
        .unwrap();
        b.finish(&dir.join(format!("{cc}.idx")), "test").unwrap();
    }

    let w = World::open(&dir).unwrap();
    let f_pc = tachyon::world::Filter::parse(&["place:postcode"], &[]);
    let names_for = |q: &str| -> (Vec<String>, Vec<String>) {
        let (hits, asked) = w.search_traced(&Query { q: q.into(), limit: 20, ..Default::default() });
        let kept: Vec<_> = hits.into_iter().filter(|h| w.keeps(&f_pc, h)).collect();
        let j: serde_json::Value = serde_json::from_str(&w.photon_json(&kept, "de")).unwrap();
        let names = j["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["properties"]["name"].as_str().map(str::to_string))
            .collect();
        let shards = asked.into_iter().map(|i| w.shards[i].meta.cc.clone()).collect();
        (names, shards)
    };

    let (n949, s949) = names_for("949");
    assert!(n949.contains(&"9490".to_string()) && n949.contains(&"9494".to_string()), "got {n949:?}");
    assert_eq!(s949, vec!["li"]);

    let (n9490, _) = names_for("9490");
    assert_eq!(n9490, vec!["9490"]);

    let (n800, s800) = names_for("800");
    assert!(n800.contains(&"8001".to_string()) && n800.contains(&"8002".to_string()) && n800.contains(&"8004".to_string()), "got {n800:?}");
    assert_eq!(s800, vec!["ch"]);

    let (n8001, _) = names_for("8001");
    assert_eq!(n8001, vec!["8001"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reverse_finds_long_street_along_its_whole_length() {
    // issue #18 / PR #22: a street merged from many OSM ways kept only the first 16 line pieces in dump
    // order, so /reverse missed the street everywhere its dropped pieces ran
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-rev-long-street", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = Builder::new("at", text::country_langs("at"));
    let (lon0, lat0) = (16.41362f64, 48.17258f64);
    for s in 0..80u32 {
        let ax = lon0 - (s as f64) * 0.00040;
        let (bx, by) = (ax + 0.00040, lat0 + 0.00002);
        let pt = |x: f64, y: f64| ((x * 1e5).round() as i32, (y * 1e5).round() as i32);
        b.add(&tachyon::build::Place {
            kind: tachyon::build::Kind::Street,
            key: "highway".into(),
            value: "residential".into(),
            names: vec!["Langegasse".into()],
            postcode: "1110".into(),
            city: "Wien".into(),
            cc: "at".into(),
            lon: ax,
            lat: lat0,
            importance: 0.2,
            osm_type: b'W',
            osm_id: 1000 + s as u64,
            lines: vec![vec![pt(ax, lat0), pt(bx, by)]],
            ..Default::default()
        });
    }
    b.add(&tachyon::build::Place {
        kind: tachyon::build::Kind::Poi,
        key: "amenity".into(),
        value: "cafe".into(),
        names: vec!["Westend Cafe".into()],
        city: "Wien".into(),
        cc: "at".into(),
        lon: lon0 - 0.035,
        lat: lat0,
        importance: 0.1,
        osm_type: b'N',
        osm_id: 9999,
        ..Default::default()
    });
    b.finish(&dir.join("at.idx"), "test").unwrap();
    let w = World::open(&dir).unwrap();
    let name = |h: &tachyon::search::Hit| w.shards[h.shard as usize].strs().string(w.shards[h.shard as usize].ent(h.ent).name);
    for (lon, label) in [(lon0, "east end"), (lon0 - 0.016, "middle"), (lon0 - 0.031, "west end")] {
        let hits = w.reverse(lon, lat0, 5, 0.5);
        let names: Vec<String> = hits.iter().map(name).collect();
        assert!(names.iter().any(|n| n == "Langegasse"), "street must be found at its {label}, got {names:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reverse_finds_ew_and_ns_side_arms_within_one_cell() {
    // 95 dense pieces on a main arm + 5 on an east-west side arm + 5 on a north-south side arm,
    // all within a single grid cell: 2D sub-cell bucketing preserves both side arms
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-rev-side-arms", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = Builder::new("at", text::country_langs("at"));
    let (lon0, lat0) = (16.41100f64, 48.17100f64);
    let pt = |x: f64, y: f64| ((x * 1e5).round() as i32, (y * 1e5).round() as i32);
    let add = |b: &mut Builder, ax: f64, ay: f64, bx: f64, by: f64, id: u64| {
        b.add(&tachyon::build::Place {
            kind: tachyon::build::Kind::Street,
            key: "highway".into(),
            value: "residential".into(),
            names: vec!["Ugasse".into()],
            postcode: "1110".into(),
            city: "Wien".into(),
            cc: "at".into(),
            lon: ax,
            lat: ay,
            importance: 0.2,
            osm_type: b'W',
            osm_id: id,
            lines: vec![vec![pt(ax, ay), pt(bx, by)]],
            ..Default::default()
        });
    };
    for s in 0..95u32 {
        let ax = lon0 + (s as f64) * 0.00001;
        add(&mut b, ax, lat0, ax + 0.00001, lat0, 1000 + s as u64);
    }
    // east-west side arm in same grid cell
    for s in 0..5u32 {
        let ax = lon0 + 0.0055 + (s as f64) * 0.00004;
        add(&mut b, ax, lat0, ax + 0.00004, lat0, 2000 + s as u64);
    }
    // north-south side arm at same longitude in same grid cell
    for s in 0..5u32 {
        let ay = lat0 + 0.0055 + (s as f64) * 0.00004;
        add(&mut b, lon0, ay, lon0, ay + 0.00004, 3000 + s as u64);
    }
    b.finish(&dir.join("at.idx"), "test").unwrap();
    let w = World::open(&dir).unwrap();
    let f = tachyon::world::Filter::parse(&[], &["street"]);
    for (lon, lat, label) in [(lon0 + 0.0056, lat0, "east-west arm"), (lon0, lat0 + 0.0056, "north-south arm")] {
        let hits = w.reverse_filtered(lon, lat, 5, 0.1, Some(&f));
        let names: Vec<String> = hits
            .iter()
            .map(|h| w.shards[h.shard as usize].strs().string(w.shards[h.shard as usize].ent(h.ent).name))
            .collect();
        assert!(names.iter().any(|n| n == "Ugasse"), "{label} must keep lines of its own, got {names:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bbox_only_finds_common_street_without_center() {
    // issue #23: a very common word ("Hauptstrasse", exceeding CAP_BYTES) with only bbox and no
    // lat/lon must still find the local street inside the box instead of returning 0 hits
    let dir = std::env::temp_dir().join(format!("tachyon-test-{}-bbox-common", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut b = Builder::new("ch", text::country_langs("ch"));
    // Add 9,000 higher-importance "Hauptstrasse" streets elsewhere in Switzerland so the posting list
    // exceeds CAP_BYTES (16 KB) and the local low-importance street is far past the top-40 global cap.
    for i in 0..9000u32 {
        b.add(&tachyon::build::Place {
            kind: tachyon::build::Kind::Street,
            key: "highway".into(),
            value: "residential".into(),
            names: vec!["Hauptstrasse".into()],
            city: format!("Ort{i}"),
            cc: "ch".into(),
            lon: 8.5 + (i % 100) as f64 * 0.002,
            lat: 47.3 + (i / 100) as f64 * 0.002,
            importance: 0.25,
            osm_type: b'W',
            osm_id: 10_000 + i as u64,
            ..Default::default()
        });
    }
    b.add(&tachyon::build::Place {
        kind: tachyon::build::Kind::Street,
        key: "highway".into(),
        value: "secondary".into(),
        names: vec!["Hauptstrasse".into()],
        postcode: "2558".into(),
        city: "Aegerten".into(),
        cc: "ch".into(),
        lon: 7.29689,
        lat: 47.12459,
        importance: 0.05,
        osm_type: b'W',
        osm_id: 902308771,
        ..Default::default()
    });
    b.finish(&dir.join("ch.idx"), "test").unwrap();

    let w = World::open(&dir).unwrap();
    let hits = w.search(&Query {
        q: "Hauptstrasse".into(),
        limit: 10,
        bbox: Some([7.29489, 47.12259, 7.29889, 47.12659]),
        typos: true,
        ..Default::default()
    });
    assert!(!hits.is_empty(), "bbox-only query for common street must find Aegerten Hauptstrasse");
    let j: serde_json::Value = serde_json::from_str(&w.photon_json(&hits, "de")).unwrap();
    assert_eq!(j["features"][0]["properties"]["osm_id"], 902308771);
    assert_eq!(j["features"][0]["properties"]["city"], "Aegerten");

    let _ = std::fs::remove_dir_all(&dir);
}
