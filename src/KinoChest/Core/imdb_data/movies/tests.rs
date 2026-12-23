use super::*;
use crate::Core::{
    models::FileFingerprint,
    omdb::{FileFacts, unmatched_record},
    parallel,
    parser::ParsedMediaFilename,
    resources,
};
use std::io::Write;
use std::path::Path;

const STANDALONE: &str = "Films/Painted Foothills (2012).mkv";
const FILM: &str = "tt9800011001\tmovie\tThe Painted Foothills\tPainted Foothills\t0\t2012\t\\N\t98\tDrama,Mystery\n";

fn movie(key: &str, title: &str, year: &str) -> AxonCatalogRecord {
    let parsed = ParsedMediaFilename {
        title: title.into(),
        year: (!year.is_empty()).then(|| year.to_string()),
        ..Default::default()
    };
    let fingerprint = FileFingerprint {
        size_bytes: 80_000_000,
        modified_unix_secs: 40,
        ..Default::default()
    };
    unmatched_record(&parsed, FileFacts::new(Path::new(key), fingerprint), 51)
}

fn standalone() -> AxonDirectoryCatalog {
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(
        STANDALONE.into(),
        movie(STANDALONE, "Painted Foothills", "2012"),
    );
    catalog
}

fn candidates(catalog: &AxonDirectoryCatalog, data: &str) -> Vec<Suggestion> {
    let mut req = Requests::new(catalog);
    let tsv = [HEADER, b"\n", data.as_bytes()].concat();
    req.read(tsv.as_slice()).unwrap();
    req.suggestions(catalog)
}

fn review_candidates(catalog: &AxonDirectoryCatalog, data: &str) -> Vec<Suggestion> {
    let mut req = Requests::new(catalog);
    let tsv = [HEADER, b"\n", data.as_bytes()].concat();
    req.read(tsv.as_slice()).unwrap();
    req.for_review(catalog)
}

#[test]
fn review_offers_each_identity_once_even_without_a_genre_or_with_a_saved_shelf() {
    let mut catalog = standalone();
    catalog
        .entries
        .get_mut(STANDALONE)
        .unwrap()
        .set_shelf_genre("Family".into());
    let original = catalog.entries.clone();
    let other =
        "tt9800011002\tmovie\tPainted Foothills!\tPainted Foothills\t0\t2012\t\\N\t87\t\\N\n";
    let data = format!("{other}{FILM}{other}");
    assert!(candidates(&catalog, &data).is_empty());
    let choices = review_candidates(&catalog, &data);
    assert_eq!(choices.len(), 2);
    assert!(
        choices
            .iter()
            .all(|s| s.key == STANDALONE && s.evidence == Evidence::Alternative)
    );
    assert_eq!(choices[0].film.id, "tt9800011001");
    let selected = choices[1].accepted(&catalog, 123).unwrap();
    assert_eq!(selected.title_imdb_id(), "tt9800011002");
    assert!(selected.details().genre.is_empty());
    assert_eq!(selected.shelf_genre(), original[STANDALONE].shelf_genre());
    assert_eq!(catalog.entries, original);
    catalog.entries.insert(STANDALONE.into(), selected);
    assert!(choices[0].accepted(&catalog, 124).is_none());
    assert!(review_candidates(&catalog, &data).is_empty());
}

#[test]
fn review_prefers_the_stated_year_then_neighbouring_years_and_orders_undated_remakes() {
    let mut catalog = standalone();
    let later = FILM.replace("1001", "1002").replace("2012", "2013");
    let earlier = FILM.replace("1001", "1003").replace("2012", "2011");
    let distant = FILM.replace("1001", "1004").replace("2012", "2024");
    let data = format!("{later}{distant}{earlier}");
    let found = review_candidates(&catalog, &data);
    assert_eq!(
        found.iter().map(|s| s.film.year).collect::<Vec<_>>(),
        [2011, 2013]
    );
    assert!(found.iter().all(|s| s.evidence == Evidence::Alternative));
    let only = review_candidates(&catalog, &later);
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].evidence, Evidence::Alternative);
    let exact = review_candidates(&catalog, &format!("{data}{FILM}"));
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].evidence, Evidence::TitleYear);
    catalog.entries.insert(
        STANDALONE.into(),
        movie(STANDALONE, "Painted Foothills", ""),
    );
    let found = review_candidates(&catalog, &data);
    assert_eq!(
        found.iter().map(|s| s.film.year).collect::<Vec<_>>(),
        [2011, 2013, 2024]
    );
    assert!(found.iter().all(|s| s.evidence == Evidence::Alternative));
}

#[test]
fn review_never_converts_invalid_data_or_manual_rows_to_possible_matches() {
    let mut catalog = standalone();
    for bad in [
        format!("{FILM}{}", FILM.replace("98\t", "89\t")),
        FILM.replace("\t0\t", "\t1\t"),
        FILM.replace("2012", "2014"),
        FILM.replace("movie", "tvMiniSeries"),
        FILM.replace("Foothills", "Mountains"),
    ] {
        assert!(review_candidates(&catalog, &bad).is_empty(), "{bad}");
    }
    catalog
        .entries
        .get_mut(STANDALONE)
        .unwrap()
        .set_manual_match(true);
    assert!(review_candidates(&catalog, &FILM.replace("2012", "2011")).is_empty());
}

#[test]
fn reviewing_a_compressed_listing_is_read_only_until_the_chosen_match_is_saved() {
    let mut catalog = standalone();
    let saved = catalog.entries.get_mut(STANDALONE).unwrap();
    saved.set_watched(true);
    saved.set_added_unix_secs(45);
    saved.set_shelf_genre("Family".into());
    saved.set_poster_url("https://images.example.test/old.jpg".into());
    let before = saved.clone();
    let dir = std::env::temp_dir().join(format!(
        "kinochest-movie-review-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    let write = |name: &str, header: &[u8], rows: &str| {
        let mut gzip = flate2::write::GzEncoder::new(
            std::fs::File::create(dir.join(name)).unwrap(),
            flate2::Compression::fast(),
        );
        gzip.write_all(header).unwrap();
        gzip.write_all(b"\n").unwrap();
        gzip.write_all(rows.as_bytes()).unwrap();
        gzip.finish().unwrap();
    };
    write(BASICS, HEADER, FILM);
    write(
        RATINGS_FILE,
        b"tconst\taverageRating\tnumVotes",
        "tt9800011001\t7.6\t14\n",
    );
    let result = find_in(&catalog, 100, &AtomicBool::new(false), &dir);
    std::fs::remove_dir_all(dir).unwrap();
    let found = result.unwrap();
    assert_eq!(found.len(), 1);
    let pick = &found[0];
    assert_eq!(pick.evidence, Evidence::TitleYear);
    assert_eq!(pick.title(), "The Painted Foothills (2012)");
    assert!(pick.detail().contains("IMDb 7.6"));
    assert_eq!(pick.page(), imdb_title_url("tt9800011001"));
    let approved = pick.accepted(&catalog, 110).unwrap();
    assert_eq!(catalog.entries[STANDALONE], before);
    assert!(approved.is_manual_match() && approved.is_watched());
    assert_eq!(approved.title_imdb_id(), "tt9800011001");
    assert_eq!(approved.details().imdb_rating, "7.6");
    assert_eq!(approved.details().genre, "Drama, Mystery");
    assert_eq!(approved.details().runtime, "98 min");
    assert_eq!(approved.poster_url(), before.poster_url());
    assert_eq!(approved.shelf_genre(), before.shelf_genre());
    assert_eq!(approved.added_unix_secs(), before.added_unix_secs());
    assert_eq!(approved.raw_filename(), before.raw_filename());
    assert_eq!(approved.file_path(), before.file_path());
    assert_eq!(approved.fingerprint(), before.fingerprint());
    catalog.entries.insert(pick.key.clone(), approved);
    assert!(pick.accepted(&catalog, 111).is_none());
    assert!(candidates(&catalog, FILM).is_empty());
}

#[test]
fn a_review_never_overwrites_existing_details_or_scores() {
    let mut catalog = standalone();
    let Some(AxonCatalogRecord::Movie { details, .. }) = catalog.entries.get_mut(STANDALONE) else {
        panic!()
    };
    details.genre = "Adventure".into();
    details.runtime = "113 min".into();
    details.imdb_rating = "6.9".into();
    details.plot = "A crossing in midwinter.".into();
    details.metacritic = "81".into();
    let existing = details.clone();
    let mut pick = candidates(&catalog, FILM).pop().unwrap();
    pick.rating = Some("8.1".into());
    assert_eq!(pick.accepted(&catalog, 123).unwrap().details(), &existing);
}

#[test]
fn a_manual_choice_a_new_edit_or_a_removed_file_invalidates_approval() {
    let mut catalog = standalone();
    let pick = candidates(&catalog, FILM).pop().unwrap();
    catalog
        .entries
        .get_mut(STANDALONE)
        .unwrap()
        .set_watched(true);
    assert!(pick.accepted(&catalog, 101).is_none());
    let live = catalog.entries.get_mut(STANDALONE).unwrap();
    live.set_watched(false);
    live.set_manual_match(true);
    assert!(!eligible(live));
    assert!(candidates(&catalog, FILM).is_empty());
    assert!(pick.accepted(&catalog, 102).is_none());
    catalog.entries.clear();
    assert!(pick.accepted(&catalog, 103).is_none());
}

#[test]
fn cancelling_movie_review_does_not_open_files_or_change_rows() {
    let catalog = standalone();
    let before = catalog.entries.clone();
    let err = find_in(
        &catalog,
        50,
        &AtomicBool::new(true),
        Path::new("no-such-movie-dataset"),
    )
    .unwrap_err();
    assert!(err.contains("cancel"));
    assert_eq!(catalog.entries, before);
}

#[test]
fn title_matches_need_one_identity_for_the_release_year_or_the_undated_name() {
    let mut catalog = standalone();
    let other =
        "tt9800011002\tmovie\tPainted Foothills\tPainted Foothills\t0\t2021\t\\N\t87\tDrama\n";
    let namesakes = format!("{other}{FILM}");
    let hit = candidates(&catalog, &namesakes);
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].page(), imdb_title_url("tt9800011001"));
    assert!(candidates(&catalog, other).is_empty());
    assert!(candidates(&catalog, &namesakes.replace("2021", "2012")).is_empty());
    assert!(candidates(&catalog, &format!("{FILM}{}", FILM.replace("98\t", "89\t"))).is_empty());
    catalog.entries.insert(
        STANDALONE.into(),
        movie(STANDALONE, "Painted Foothills", ""),
    );
    assert!(candidates(&catalog, &namesakes).is_empty());
    let unique = candidates(&catalog, FILM);
    assert_eq!(unique.len(), 1);
    assert_eq!(unique[0].evidence, Evidence::UniqueTitle);
}

const FIRST: &str = "Set/Silver Delta 1.mkv";
const SECOND: &str = "Set/Silver Delta 2.mkv";
const SET: &str = "tt9800012002\tmovie\tSilver Delta: North Wind\tSilver Delta: North Wind\t0\t2011\t\\N\t100\tDrama\n\
    tt9800012003\tmovie\tSilver Delta: Archive\tSilver Delta: Archive\t0\t2009\t\\N\t91\tDocumentary\n\
    tt9800012004\tmovie\tSilver Delta: Coda\tSilver Delta: Coda\t0\t2010\t\\N\t12\tShort\n\
    tt9800012001\tmovie\tSilver Delta: East Wind\tSilver Delta: East Wind\t0\t2008\t\\N\t84\tDrama\n";

fn collection(anchor: &str, second: &str, year: &str) -> AxonDirectoryCatalog {
    let mut catalog = AxonDirectoryCatalog::default();
    let mut first = movie(FIRST, "Silver Delta: East Wind", "2008");
    if let AxonCatalogRecord::Movie { imdb_id, .. } = &mut first {
        *imdb_id = anchor.into();
    }
    catalog.entries.insert(FIRST.into(), first);
    catalog
        .entries
        .insert(second.into(), movie(second, "Silver Delta 2", year));
    catalog
}

#[test]
fn a_known_movie_anchors_the_set_only_until_its_identity_changes() {
    let mut catalog = collection("tt9800012001", SECOND, "");
    let hits = candidates(&catalog, SET);
    assert_eq!(hits.len(), 1);
    let pick = &hits[0];
    assert_eq!(pick.key, SECOND);
    assert_eq!(pick.evidence, Evidence::Position(2));
    assert_eq!(
        pick.accepted(&catalog, 110).unwrap().title_imdb_id(),
        "tt9800012002"
    );
    catalog
        .entries
        .get_mut(FIRST)
        .unwrap()
        .set_raw_filename("Silver Delta 4.mkv".into());
    assert!(pick.accepted(&catalog, 110).is_none());
    catalog.entries.remove(FIRST);
    assert!(pick.accepted(&catalog, 110).is_none());
}

#[test]
fn an_imported_page_alone_can_establish_release_order_without_changing_the_saved_match() {
    let mut catalog = collection("", SECOND, "");
    let Some(AxonCatalogRecord::Movie { imdb_url, .. }) = catalog.entries.get_mut(FIRST) else {
        panic!()
    };
    *imdb_url = "https://m.imdb.com/title/tt9800012001/?ref_=tt9800012002".into();
    let original = catalog.entries[FIRST].clone();
    let hits = candidates(&catalog, SET);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].key, SECOND);
    assert_eq!(hits[0].evidence, Evidence::Position(2));
    assert_eq!(
        hits[0].accepted(&catalog, 112).unwrap().title_imdb_id(),
        "tt9800012002"
    );
    assert_eq!(catalog.entries[FIRST], original);
}

#[test]
fn conflicting_or_invalid_anchor_pages_block_both_search_and_pending_approval() {
    for bad in [
        "https://www.imdb.com/title/tt9800012002/",
        "https://example.test/title/tt9800012001/",
    ] {
        let mut catalog = collection("tt9800012001", SECOND, "");
        let pick = candidates(&catalog, SET).pop().unwrap();
        let Some(AxonCatalogRecord::Movie { imdb_url, .. }) = catalog.entries.get_mut(FIRST) else {
            panic!()
        };
        *imdb_url = bad.into();
        assert!(candidates(&catalog, SET).is_empty());
        assert!(pick.accepted(&catalog, 112).is_none());
    }
}

#[test]
fn an_incomplete_numbered_listing_cannot_shift_a_later_feature_into_its_slot() {
    let catalog = collection("tt9800012001", SECOND, "");
    for (year, runtime) in [(r"\N", "99"), ("2010", r"\N")] {
        let partial = format!(
            "tt9800012100\tmovie\tSilver Delta Part II\tSilver Delta Part II\t0\t{year}\t\\N\t{runtime}\tDrama\n"
        );
        for data in [format!("{partial}{SET}"), format!("{SET}{partial}")] {
            assert!(candidates(&catalog, &data).is_empty());
            // An unconfirmed later instalment does not change the order of
            // files that precede its explicit number.
            assert_eq!(
                candidates(&catalog, &data.replace("Part II", "Part III")).len(),
                1
            );
        }
    }
}

#[test]
fn an_undated_feature_cannot_promote_another_movie_by_release_order() {
    let mut catalog = collection("tt9800012001", SECOND, "");
    catalog.entries.extend(standalone().entries);
    for names in [
        "Silver Delta: Hill Road\tHill Road",
        "Hill Road\tSilver Delta: Hill Road",
    ] {
        let unknown = format!("tt9800012101\tmovie\t{names}\t0\t\\N\t\\N\t94\tDrama\n");
        for data in [
            format!("{unknown}{SET}{FILM}"),
            format!("{SET}{FILM}{unknown}"),
        ] {
            let matches = candidates(&catalog, &data);
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0].key, STANDALONE);
            assert_eq!(matches[0].evidence, Evidence::TitleYear);
            for ignored in [
                data.replace("94\tDrama", "41\tDrama"),
                data.replace("94\tDrama", "94\tDocumentary"),
            ] {
                let hits = candidates(&catalog, &ignored);
                assert_eq!(hits.len(), 2);
                assert!(
                    hits.iter()
                        .any(|s| s.key == SECOND && s.evidence == Evidence::Position(2))
                );
            }
        }
    }
}

#[test]
fn an_undated_feature_with_a_numbered_alias_only_blocks_its_own_and_later_positions() {
    let catalog = collection("tt9800012001", SECOND, "");
    for names in [
        "Silver Delta: Hill Road\tSilver Delta Part III",
        "Silver Delta Part III\tSilver Delta: Hill Road",
    ] {
        let data = format!("{SET}tt9800012102\tmovie\t{names}\t0\t\\N\t\\N\t94\tDrama\n");
        let hits = candidates(&catalog, &data);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].evidence, Evidence::Position(2));
        assert!(candidates(&catalog, &data.replace("Part III", "Part II")).is_empty());
    }
}

#[test]
fn release_order_requires_a_complete_local_set_and_agreement_with_all_evidence() {
    // A direct title-and-year match for the first file is valid evidence
    // for that file alone. Until accepted, it cannot anchor its neighbour.
    let unlinked = collection("", SECOND, "");
    let direct = candidates(&unlinked, SET);
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].key, FIRST);
    assert_eq!(direct[0].evidence, Evidence::TitleYear);
    for invalid in [
        collection("tt9800012002", SECOND, ""),
        collection("tt9800012001", SECOND, "2010"),
        collection("tt9800012001", "Set/Silver Delta 3.mkv", ""),
        collection("tt9800012001", "Another/Silver Delta 2.mkv", ""),
    ] {
        assert!(candidates(&invalid, SET).is_empty());
    }
    let catalog = collection("tt9800012001", SECOND, "");
    assert!(candidates(&catalog, &SET.replace("North Wind", "Part III")).is_empty());
    assert!(candidates(&catalog, &SET.replace("2011", "2008")).is_empty());
    assert!(candidates(&catalog, &SET.replace("100\t", "42\t")).is_empty());
}

#[test]
fn a_miniseries_requires_a_complete_set_of_parts_in_one_folder() {
    let series =
        "tt9800013001\ttvMiniSeries\tLantern Trails\tLantern Trails\t0\t2007\t2007\t160\tMystery\n";
    let part1 = "Tapes/Lantern.Trails.2007.Part1.mkv";
    let mut catalog = AxonDirectoryCatalog::default();
    catalog
        .entries
        .insert(part1.into(), movie(part1, "Lantern Trails", "2007"));
    assert!(candidates(&catalog, series).is_empty());
    for invalid in [
        "Tapes/Lantern.Trails.2007.Part3.mkv",
        "Tapes/Lantern.Trails.2007.Disc1.mkv",
        "Other/Lantern.Trails.2007.Part2.mkv",
    ] {
        catalog
            .entries
            .insert(invalid.into(), movie(invalid, "Lantern Trails", "2007"));
        assert!(candidates(&catalog, series).is_empty());
        catalog.entries.remove(invalid);
    }
    let part2 = "Tapes/Lantern.Trails.2007.Part2.mkv";
    catalog
        .entries
        .insert(part2.into(), movie(part2, "Lantern Trails", "2007"));
    let reviewed = candidates(&catalog, series);
    assert_eq!(reviewed.len(), 2);
    let mut reserved = catalog.clone();
    reserved
        .entries
        .get_mut(part2)
        .unwrap()
        .set_manual_match(true);
    assert!(candidates(&reserved, series).is_empty());
    assert!(
        reviewed
            .iter()
            .find(|p| p.key == part1)
            .unwrap()
            .accepted(&reserved, 70)
            .is_none()
    );
    let mut stale = catalog.clone();
    stale.entries.remove(part2);
    assert!(
        reviewed
            .iter()
            .find(|p| p.key == part1)
            .unwrap()
            .accepted(&stale, 70)
            .is_none()
    );
    for pick in reviewed {
        assert_eq!(pick.evidence, Evidence::Miniseries);
        assert!(!pick.detail().contains("160 min"));
        let accepted = pick.accepted(&catalog, 60).unwrap();
        assert_eq!(accepted.title_imdb_id(), "tt9800013001");
        assert_eq!(accepted.file_path(), pick.key);
        assert!(accepted.details().runtime.is_empty());
    }
}

const SUBTITLED: &str = "tt9800013104\tmovie\tVoyages of the Mariners: South\tThe Fourth\t0\t2014\t\\N\t103\tAction\n\
    tt9800013101\tmovie\tVoyages of the Mariners: East\tThe First\t0\t2001\t\\N\t101\tAction\n\
    tt9800013105\tmovie\tVoyages of the Mariners: West\tThe Fifth\t0\t2017\t\\N\t104\tAction\n\
    tt9800013103\tmovie\tVoyages of the Mariners: North\tThe Third\t0\t2008\t\\N\t99\tAction\n\
    tt9800013102\tmovie\tVoyages of the Mariners: Sunset\tThe Second\t0\t2004\t\\N\t98\tAction\n";

#[test]
fn isolated_numbered_sequels_use_the_full_distinctive_subtitle_sequence_for_review() {
    let mut all = AxonDirectoryCatalog::default();
    for n in 2..=5 {
        let title = format!("Voyages of the Mariners {n}");
        let key = format!("Shelf/{title}.mkv");
        let mut single = AxonDirectoryCatalog::default();
        single.entries.insert(key.clone(), movie(&key, &title, ""));
        assert!(candidates(&single, SUBTITLED).is_empty());
        let found = review_candidates(&single, SUBTITLED);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].evidence, Evidence::Alternative);
        assert_eq!(found[0].film.id, format!("tt980001310{n}"));
        assert!(eligible(&single.entries[&key]));
        all.entries
            .insert(key.clone(), single.entries[&key].clone());
    }
    let found = review_candidates(&all, SUBTITLED);
    assert_eq!(found.len(), 4);
    let approved = found[0].accepted(&all, 42).unwrap();
    all.entries.insert(found[0].key.clone(), approved);
    assert!(found[1].accepted(&all, 43).is_none());
    let remaining = review_candidates(&all, SUBTITLED);
    assert_eq!(remaining.len(), 3);
    assert_eq!(remaining[0].evidence, Evidence::Alternative);
    let key = "Shelf/Voyages.of.the.Mariners.3.2008.1080p.mkv";
    let mut dated = AxonDirectoryCatalog::default();
    dated
        .entries
        .insert(key.into(), movie(key, "Voyages of the Mariners 3", "2008"));
    assert_eq!(
        review_candidates(&dated, SUBTITLED)[0].film.id,
        "tt9800013103"
    );
    dated
        .entries
        .insert(key.into(), movie(key, "Voyages of the Mariners 3", "2014"));
    assert!(review_candidates(&dated, SUBTITLED).is_empty());
    let key = "Shelf/Voyages.of.the.Mariners.3.2014.1080p.mkv";
    let mut conflict = AxonDirectoryCatalog::default();
    conflict
        .entries
        .insert(key.into(), movie(key, "Voyages of the Mariners 3", ""));
    assert!(review_candidates(&conflict, SUBTITLED).is_empty());
}

#[test]
fn unanchored_sequels_reject_weak_ambiguous_or_contradictory_evidence() {
    let mut catalog = AxonDirectoryCatalog::default();
    let title = "Voyages of the Mariners 4";
    let key = "Shelf/Voyages of the Mariners 4.mkv";
    catalog.entries.insert(key.into(), movie(key, title, ""));
    for data in [
        SUBTITLED.replace("2008", "2004"),
        SUBTITLED.replace("2008", r"\N"),
        SUBTITLED.replace("99\tAction", "\\N\tAction"),
        SUBTITLED.replace(": North", " North"),
        SUBTITLED.replace(": North", ": East"),
        SUBTITLED.replace("The Second", "Voyages of the Mariners Part III"),
        format!(
            "{SUBTITLED}tt9800013106\tmovie\tVoyages of the Mariners Part II\tUnknown\t0\t2003\t\\N\t\\N\tAction\n"
        ),
    ] {
        assert!(review_candidates(&catalog, &data).is_empty(), "{data}");
    }
    let other = "Shelf/Voyages of the Mariners 4.mp4";
    catalog
        .entries
        .insert(other.into(), movie(other, title, ""));
    assert!(review_candidates(&catalog, SUBTITLED).is_empty());
    let mut short = AxonDirectoryCatalog::default();
    let key = "Shelf/Mariners 4.mkv";
    short
        .entries
        .insert(key.into(), movie(key, "Mariners 4", ""));
    assert!(
        review_candidates(
            &short,
            &SUBTITLED.replace("Voyages of the Mariners", "Mariners")
        )
        .is_empty()
    );
}

#[test]
fn verification_checks_the_actual_drive_files_and_release_order_anchor() {
    use crate::Core::rematch::review::{Proposal, verify};
    use std::fs;
    let root = std::env::temp_dir().join(format!(
        "kc-verify-movies-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("Set")).unwrap();
    let mut catalog = collection("tt9800012001", SECOND, "");
    let drive = crate::Core::media_identity::root_id(&root).unwrap();
    for (name, row) in &mut catalog.entries {
        let path = root.join(name);
        fs::write(&path, b"film").unwrap();
        row.set_fingerprint(crate::Core::scanner::compute_fingerprint(&path).unwrap());
    }
    let candidates = candidates(&catalog, SET);
    let found = || candidates.iter().cloned().map(Proposal::Movie).collect();
    let active = AtomicBool::new(false);
    assert_eq!(verify(&root, &drive, found(), &active).unwrap().len(), 1);
    assert!(verify(&root, "another drive", found(), &active).is_err());
    assert!(
        verify(&root, &drive, found(), &AtomicBool::new(true))
            .unwrap()
            .is_empty()
    );
    fs::write(root.join(FIRST), b"replacement").unwrap();
    assert!(verify(&root, &drive, found(), &active).unwrap().is_empty());
    fs::remove_file(root.join(SECOND)).unwrap();
    assert!(verify(&root, &drive, found(), &active).unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn review_rechecks_visible_siblings_even_when_the_number_of_files_stays_constant() {
    let mut catalog = collection("tt9800012001", SECOND, "");
    catalog.entries.extend(standalone().entries);
    let picks = review_candidates(&catalog, &format!("{FILM}{SET}"));
    assert_eq!(picks.len(), 2);
    let accepted = |catalog: &AxonDirectoryCatalog, hidden: &BTreeMap<_, _>| {
        let mut pending: Vec<_> = picks
            .iter()
            .filter_map(|pick| pick.accepted_for_review(catalog, 73).map(|row| (pick, row)))
            .collect();
        // Each individual target still matches. Only the evidence changed.
        assert_eq!(pending.len(), 2);
        retain_current_sets(catalog, hidden, &mut pending, |s| Some(*s));
        pending
            .into_iter()
            .map(|(s, _)| s.key.clone())
            .collect::<Vec<_>>()
    };
    let empty = BTreeMap::new();
    assert_eq!(accepted(&catalog, &empty), [STANDALONE, SECOND]);
    let original = catalog.entries.remove(FIRST).unwrap();
    assert_eq!(accepted(&catalog, &empty), [STANDALONE]);
    assert_eq!(
        accepted(
            &catalog,
            &BTreeMap::from([(FIRST.to_owned(), original.clone())])
        ),
        [STANDALONE]
    );
    catalog
        .entries
        .insert("Set/Silver Delta 1.mp4".into(), original.clone());
    assert_eq!(accepted(&catalog, &empty), [STANDALONE]);
    catalog.entries.remove("Set/Silver Delta 1.mp4");
    let mut shifted = original.clone();
    shifted.set_raw_filename("Silver Delta 3.mkv".into());
    catalog.entries.insert(FIRST.into(), shifted);
    assert_eq!(accepted(&catalog, &empty), [STANDALONE]);
    let mut replaced = original.clone();
    replaced.set_fingerprint(FileFingerprint {
        size_bytes: 1,
        ..*original.fingerprint()
    });
    catalog.entries.insert(FIRST.into(), replaced);
    assert_eq!(accepted(&catalog, &empty), [STANDALONE]);
    catalog.entries.insert(FIRST.into(), original);
    assert_eq!(accepted(&catalog, &empty), [STANDALONE, SECOND]);
}

#[test]
fn multipart_reviews_share_one_snapshot_per_folder_and_check_hidden_files_after_the_last_window() {
    resources::worker_limit();
    let data =
        "tt9800013001\ttvMiniSeries\tLantern Trails\tLantern Trails\t0\t2007\t2007\t160\tMystery\n";
    let mut catalog = AxonDirectoryCatalog::default();
    for i in 0..80 {
        for part in 1..=3 {
            let key = format!("Group{i:02}/Lantern.Trails.2007.Part{part}.mkv");
            catalog
                .entries
                .insert(key.clone(), movie(&key, "Lantern Trails", "2007"));
        }
    }
    let mut batch: Vec<_> = review_candidates(&catalog, data)
        .into_iter()
        .map(|s| {
            assert_eq!(s.evidence, Evidence::Miniseries);
            let accepted = s.accepted_for_review(&catalog, 73).unwrap();
            (s, accepted)
        })
        .collect();
    assert_eq!(batch.len(), 240);
    for parts in batch.as_chunks::<3>().0 {
        let group = parts[0].0.group.as_ref().unwrap();
        assert_eq!(group.members.len(), 3);
        assert!(
            parts
                .iter()
                .all(|(pick, _)| Arc::ptr_eq(group, pick.group.as_ref().unwrap()))
        );
    }
    let extra = movie("Trailer.mkv", "Trailer", "2007");
    let mut hidden: BTreeMap<_, _> = (0..parallel::ROW_BATCH)
        .map(|n| (format!("Extras/{n}.mkv"), extra.clone()))
        .collect();
    let duplicate = "Group79/Lantern.Trails.2007.Part2.mp4";
    hidden.insert(
        duplicate.to_owned(),
        movie(duplicate, "Lantern Trails", "2007"),
    );
    retain_current_sets(&catalog, &hidden, &mut batch, |s| Some(s));
    assert_eq!(batch.len(), 237);
    assert!(!batch.iter().any(|(s, _)| s.key.starts_with("Group79/")));
}

#[test]
fn selected_movie_parts_check_the_shared_evidence_only_once_per_pass() {
    let data =
        "tt9800013001\ttvMiniSeries\tLantern Trails\tLantern Trails\t0\t2007\t2007\t160\tMystery\n";
    let mut catalog = AxonDirectoryCatalog::default();
    for n in 1..=3 {
        let key = format!("Lantern.Trails.2007.Part{n}.mkv");
        catalog
            .entries
            .insert(key.clone(), movie(&key, "Lantern Trails", "2007"));
    }
    let movies = review_candidates(&catalog, data);
    assert_eq!(movies.len(), 3);
    let mut groups = VerifiedGroups::default();
    let mut visits = 0;
    for film in &movies {
        assert!(groups.unchanged(film, |_| {
            visits += 1;
            true
        }));
    }
    assert_eq!(visits, 6);
    let mut groups = VerifiedGroups::default();
    for film in &movies {
        assert!(!groups.unchanged(film, |(key, _)| !key.ends_with("Part2.mkv")));
    }
}

#[test]
fn direct_and_alternative_movies_keep_catalogue_order_genres_and_ratings_across_windows() {
    resources::worker_limit();
    let mut catalog = AxonDirectoryCatalog::default();
    let data = format!(
        "{}{}",
        FILM.replace("1001", "1002").replace("2012", "2014"),
        FILM
    );
    let first = movie("Painted.mkv", "Painted Foothills", "2012");
    let other = movie("Other.mkv", "Painted Foothills", "2013");
    let mut expected = Vec::new();
    for i in 0..parallel::ROW_BATCH + 7 {
        let key = format!("Shelf/{i:05}.mkv");
        let ambiguous = i % 7 == 0 || i == parallel::ROW_BATCH;
        catalog.entries.insert(
            key.clone(),
            if ambiguous {
                other.clone()
            } else {
                first.clone()
            },
        );
        expected.push((
            key.clone(),
            if ambiguous {
                Evidence::Alternative
            } else {
                Evidence::TitleYear
            },
            "tt9800011001",
            Some("7.4"),
        ));
        if ambiguous {
            expected.push((key, Evidence::Alternative, "tt9800011002", None));
        }
    }
    let mut matches = review_candidates(&catalog, &data);
    let ratings = Ratings::read(
        &b"tconst\taverageRating\tnumVotes\ntt9800011001\t7.4\t20\n"[..],
        78,
    )
    .unwrap();
    attach_ratings(&mut matches, &ratings);
    assert_eq!(matches.len(), expected.len());
    for (s, (key, evidence, id, score)) in matches.iter().zip(expected) {
        assert_eq!(s.key, key);
        assert_eq!(s.evidence, evidence);
        assert_eq!(s.film.id, id);
        assert_eq!(s.rating.as_deref(), score);
        assert_eq!(s.film.genre, "Drama, Mystery");
        assert!(s.group.is_none());
    }
}

#[test]
fn numbered_folders_share_title_data_without_sharing_anchors_or_approval() {
    resources::worker_limit();
    let mut catalog = AxonDirectoryCatalog::default();
    let mut expected = Vec::new();
    for i in 0..96 {
        let key = format!("Group{i:02}/Silver Delta 1.mkv");
        let mut first = movie(&key, "Silver Delta: East Wind", "2008");
        if let AxonCatalogRecord::Movie { imdb_id, .. } = &mut first {
            *imdb_id = if i % 3 == 0 {
                "tt9800012002"
            } else {
                "tt9800012001"
            }
            .to_owned();
        }
        catalog.entries.insert(key, first);
        let next = format!("Group{i:02}/Silver Delta 2.mkv");
        catalog
            .entries
            .insert(next.clone(), movie(&next, "Silver Delta 2", ""));
        if i % 3 != 0 {
            expected.push((next, Evidence::Position(2), "tt9800012002"));
        }
        let other = format!("Group{i:02}/Voyages of the Mariners 4.mkv");
        catalog.entries.insert(
            other.clone(),
            movie(&other, "Voyages of the Mariners 4", ""),
        );
        expected.push((other, Evidence::Alternative, "tt9800013104"));
    }
    let snapshot = format!("{SET}{SUBTITLED}");
    assert_eq!(candidates(&catalog, &snapshot).len(), 64);
    let suggestions = review_candidates(&catalog, &snapshot);
    assert_eq!(suggestions.len(), expected.len());
    let mut proposed = Vec::new();
    for (s, (key, evidence, id)) in suggestions.into_iter().zip(expected) {
        assert_eq!(s.key, key);
        assert_eq!(s.evidence, evidence);
        assert_eq!(s.film.id, id);
        let row = s.accepted_for_review(&catalog, 90).unwrap();
        proposed.push((s, row));
    }
    let duplicate = "Group95/Voyages of the Mariners 4.mp4";
    let hidden = BTreeMap::from([(
        duplicate.to_owned(),
        movie(duplicate, "Voyages of the Mariners 4", ""),
    )]);
    retain_current_sets(&catalog, &hidden, &mut proposed, |s| Some(s));
    assert_eq!(proposed.len(), 159);
    assert_eq!(proposed.last().unwrap().0.key, "Group95/Silver Delta 2.mkv");
}
