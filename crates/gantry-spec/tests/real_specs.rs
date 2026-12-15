//! The vendored real Box specs must always ingest cleanly — the earliest
//! form of the "generate the real spec" primary CI signal (VR-1.1 lineage).

use std::collections::BTreeMap;
use std::path::PathBuf;

use gantry_spec::SpecSet;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/specs")
        .join(name)
}

#[test]
fn the_full_real_spec_set_ingests() {
    let set = SpecSet::load(&[
        fixture("openapi.json"),
        fixture("openapi-v2025.0.json"),
        fixture("openapi-v2026.0.json"),
    ])
    .expect("the vendored Box specs must ingest without errors");

    let versions: Vec<&str> = set
        .documents
        .iter()
        .map(|d| d.api_version.as_str())
        .collect();
    assert_eq!(versions, ["2024.0", "2025.0", "2026.0"]);

    let base = &set.documents[0];
    // Counts as of the vendored snapshot (see fixtures/specs/README.md).
    // If a spec refresh changes them, updating these numbers is the
    // deliberate, reviewed act the determinism rules want (FR-6.2, VR-6).
    assert_eq!(base.operations.len(), 297);
    assert_eq!(base.schemas.len(), 325);
    assert_eq!(base.managers().len(), 73);

    assert_eq!(set.documents[1].operations.len(), 37);
    assert_eq!(set.documents[2].operations.len(), 49);

    // Every operation everywhere is grouped and identified.
    for doc in &set.documents {
        for op in &doc.operations {
            assert!(!op.id.is_empty() && !op.manager.is_empty());
        }
    }

    // The whole set lowers into typed IR with zero errors; the counts are
    // pinned so growth and free-form holes only change deliberately (NF-1,
    // VR-6 lineage).
    let lowering = gantry_spec::lower(&set).expect("the vendored Box specs must lower");
    // The committed names lock matches what lowering produces — a refresh that
    // adds or moves a synthesized name regenerates it (`gantry lock`) in the
    // same, reviewed change (fixtures/specs/README.md).
    let lock = set
        .names_lock
        .as_ref()
        .expect("fixtures/specs/names.lock is committed");
    let versions = set.documents.iter().map(|d| d.api_version.as_str());
    let drift = lock.restricted_to(versions).drift(&lowering.names);
    assert!(
        drift.is_clean(),
        "names.lock is out of date: {drift:?}; run `gantry lock`"
    );
    // After structural dedupe (D-127) identical inline shapes collapse, the
    // version merge (D-190) collapses 21 same-named cross-version schemas (16
    // structs + 5 enums) into one superset each, stripping the auto-set
    // `box-version` header (D-191) drops its 2 inline version enums,
    // recognizing the nullable-`$ref` `oneOf`/`anyOf` idiom (D-195) resolves
    // 9 fields straight to their referenced type instead of synthesizing an
    // opaque structural union for each, and the v2026.0 Box Query / Query
    // Insights release adds 16 new decls. D-196 gives 3 of those — including
    // `QueryResultEntry`'s open metadata bag — a real extra-fields
    // representation instead of a silent drop. The same silent drop applied to
    // `GenericSource`/`AiExtractResponse`, which D-195's fix also caught:
    // 900 → 879 → 877 → 868 → 884 decls (486 synthesized). The 2026-10 refresh
    // adds upload-session planning (4 structs) and the Japanese ZIP sign-input
    // validation (1 struct + its synthesized type enum): → 890. The 2026-10-28
    // refresh adds Shuttle (content migration) and Document Split to v2026.0
    // and one-time passcodes on shared links: → 1017. The 2026-11-08 refresh adds
    // metadata-template filters to legal hold assignments: → 1018. The 2026-11-13
    // refresh adds BoxSign signer verification methods (two unions, their
    // variants and type enums) and invite auto roll-in: → 1029. The 2026-12-14
    // refresh adds the v2026.0 AI Sessions API (2 structs, 3 enums): → 1034. Splitting
    // the file permissions out of `SharedLinkPermissions` (1 struct): → 1035.
    assert_eq!(lowering.program.decls.len(), 1035);
    let stats = &lowering.stats;
    assert_eq!(
        (stats.structs, stats.unions, stats.discriminated_unions),
        (695, 43, 31)
    );
    assert_eq!((stats.enums, stats.aliases), (293, 4));
    assert_eq!(stats.synthesized, 540);
    assert_eq!(stats.json_value_sites, 19);

    // Operations: every one lowered, with classified success shapes.
    assert_eq!(lowering.program.operations.len(), 383);
    assert_eq!(stats.operations, 383);
    assert_eq!(
        (
            stats.empty_responses,
            stats.binary_responses,
            stats.text_responses,
            stats.redirect_responses
        ),
        (67, 4, 1, 0)
    );
    // Nineteen `#variation` ids became structured variations (D-104).
    let variations = lowering
        .program
        .operations
        .iter()
        .filter(|op| op.variation.is_some())
        .count();
    assert_eq!(variations, 19);
    // The base-URL quirk (G-2): non-default servers map to the closed set.
    let non_default = lowering
        .program
        .operations
        .iter()
        .filter(|op| op.base_url != gantry_ir::BaseUrl::Api)
        .count();
    // 15 since the 2026-10 refresh: upload-session planning rides the
    // upload-session server like the rest of the chunked-upload endpoints.
    assert_eq!(non_default, 15);

    // The semantic pass verifies the whole real program (FR-3): every
    // reference bound, every type well-formed, identities unique.
    let analysis = gantry_sema::analyze(&lowering.program)
        .expect("the real program must pass semantic analysis");
    assert_eq!(analysis.managers.len(), 89);
    let indexed: usize = analysis.managers.values().map(Vec::len).sum();
    assert_eq!(indexed, 383);

    // Every declaration carries a reachability entry, and the split between
    // sole-owned (goes to a per-manager file, D-201), shared/orphaned (stays
    // in the catch-all), and true orphans is pinned so it only moves
    // deliberately with the spec (VR-6 lineage), exactly like the decl and
    // operation counts above.
    assert_eq!(analysis.decl_managers.len(), lowering.program.decls.len());
    let sole = (0..lowering.program.decls.len())
        .filter(|&i| analysis.sole_manager(i).is_some())
        .count();
    let orphan = analysis
        .decl_managers
        .iter()
        .filter(|owners| owners.is_empty())
        .count();
    // The 2026-10 refresh: its 6 new decls are each sole-owned, and
    // `CollaborationItem` now references `WebLinkMini`, adopting a former
    // orphan into the shared set. The 2026-10-28 refresh adds 127 decls: 117
    // sole-owned, 10 shared, no new orphans. The 2026-11-13 refresh adds 11: 8
    // sole-owned, 3 shared, no new orphans. The 2026-12-14 refresh (AI
    // Sessions) adds 5, raising the sole-owned count by 4; no new orphans.
    // Split from the file permissions, `SharedLinkPermissions` belongs to
    // enterprise configurations alone: one more sole-owned.
    assert_eq!((sole, orphan), (791, 36));
}

/// Box's conditional reads (the "Ensure consistency" etag flow): exactly the
/// operations whose spec declares a 304 for an `If-None-Match` header get an
/// `…_if_modified` variant. Copy also declares a 304 but takes no
/// `If-None-Match`, so a 304 can't happen and it gets none.
#[test]
fn conditional_reads_are_the_304_operations_with_an_etag_header() {
    let set = SpecSet::load(&[
        fixture("openapi.json"),
        fixture("openapi-v2025.0.json"),
        fixture("openapi-v2026.0.json"),
    ])
    .unwrap();
    let lowering = gantry_spec::lower(&set).unwrap();
    let mut conditional: Vec<String> = lowering
        .program
        .operations
        .iter()
        .filter_map(|op| {
            let read = op.conditional.as_ref()?;
            Some(format!(
                "{}.{}{} -> {} ({})",
                op.manager.as_str(),
                op.name.as_str(),
                op.variation
                    .as_ref()
                    .map(|v| format!("#{}", v.as_str()))
                    .unwrap_or_default(),
                read.name.as_str(),
                read.etag.as_str()
            ))
        })
        .collect();
    conditional.sort();
    assert_eq!(
        conditional,
        [
            "files.get -> get_if_modified (if-none-match)",
            "folders.get -> get_if_modified (if-none-match)",
            "shared_links_files.get_shared_items -> get_shared_items_if_modified (if-none-match)",
            "shared_links_folders.get_shared_items#folders -> get_shared_items_if_modified (if-none-match)",
            "shared_links_web_links.get_shared_items#web_links -> get_shared_items_if_modified (if-none-match)",
            // From fixtures/specs/supplements.json: upstream omits the header.
            "web_links.get -> get_if_modified (if-none-match)",
        ]
    );
}

/// Method names never fall through to a meaningless numeric collision suffix,
/// and the curated endpoints (D-194) carry their intended names.
#[test]
fn method_names_are_curated_not_collision_suffixed() {
    let set = SpecSet::load(&[
        fixture("openapi.json"),
        fixture("openapi-v2025.0.json"),
        fixture("openapi-v2026.0.json"),
    ])
    .unwrap();
    let lowering = gantry_spec::lower(&set).unwrap();

    let named = |manager: &str, name: &str| {
        lowering
            .program
            .operations
            .iter()
            .any(|op| op.manager.as_str() == manager && op.name.as_str() == name)
    };
    // The two /files/content uploads used to collide on `createFileContent`
    // (one losing to `createFileContent2`); the transfer endpoint leaked Box's
    // literal root-folder `0`.
    assert!(named("uploads", "uploadFile"), "upload-new-file name");
    assert!(named("uploads", "uploadFileVersion"), "upload-version name");
    assert!(named("transfer", "transferFolders"), "transfer name");
    assert!(named("search", "queryByMetadata"), "metadata-query name");
    assert!(
        !lowering
            .program
            .operations
            .iter()
            .any(|op| op.name.as_str().eq_ignore_ascii_case("createFileContent2")),
        "the createFileContent collision must be gone"
    );

    // No method name ends in a bare numeric collision suffix. `oauth2` is a
    // legitimate protocol name (`/oauth2/revoke`), not a `_2` disambiguator, so
    // the guard targets the `<name>2`/`<name>0` shape a real name never takes.
    for op in &lowering.program.operations {
        let name = op.name.as_str();
        let ends_digit = name.ends_with(|c: char| c.is_ascii_digit());
        let is_oauth = name.to_ascii_lowercase().contains("oauth2");
        assert!(
            !ends_digit || is_oauth,
            "operation {}/{} has a collision-suffixed name",
            op.manager.as_str(),
            name
        );
    }
}

#[test]
fn the_spec_fingerprint_is_deterministic_and_order_sensitive() {
    let load = |files: &[PathBuf]| SpecSet::load(files).unwrap().fingerprint();
    let base_then_2025 = [fixture("openapi.json"), fixture("openapi-v2025.0.json")];
    let reversed = [fixture("openapi-v2025.0.json"), fixture("openapi.json")];

    // Deterministic: same inputs in the same order → same fingerprint (NF-7).
    assert_eq!(load(&base_then_2025), load(&base_then_2025));
    // Sixteen lowercase hex digits.
    let fp = load(&base_then_2025);
    assert_eq!(fp.len(), 16);
    assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));

    // Load order changes the fingerprint (the set is ordered — base first).
    assert_ne!(load(&base_then_2025), load(&reversed));
    // Adding a document changes it.
    assert_ne!(load(&base_then_2025), load(&[fixture("openapi.json")]));
}

/// Synthesized type names never fall through to a numeral collision suffix
/// where real structure can tell them apart (D-127's fallback chain). The one
/// honest exception: `Classification.$template` is shadowed by a real
/// component literally named `ClassificationTemplate`, so no structural
/// spelling is free. A union's `VariantN` is a position, not a collision
/// suffix.
#[test]
fn synthesized_names_are_not_collision_suffixed() {
    let set = SpecSet::load(&[
        fixture("openapi.json"),
        fixture("openapi-v2025.0.json"),
        fixture("openapi-v2026.0.json"),
    ])
    .unwrap();
    let lowering = gantry_spec::lower(&set).unwrap();
    let suffixed: Vec<&str> = lowering
        .synthesis_log
        .iter()
        .map(|(_, name)| name.as_str())
        .filter(|name| {
            let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
            stem.len() < name.len()
                && stem.ends_with(|c: char| c.is_ascii_lowercase())
                && !stem.ends_with("Variant")
        })
        .collect();
    assert_eq!(suffixed, ["ClassificationTemplate2"]);
}

/// The one namesake the engine can't keep apart by itself: a component Box
/// names the same as a type already synthesized from another API version. The
/// synthesized name is published and the component's name is Box's, so a person
/// has to choose: rename the synthesized type in `names.lock`, which is a
/// breaking change. A refresh that adds one fails here.
#[test]
fn no_component_shares_a_synthesized_name_across_versions() {
    let set = SpecSet::load(&[
        fixture("openapi.json"),
        fixture("openapi-v2025.0.json"),
        fixture("openapi-v2026.0.json"),
    ])
    .unwrap();
    let names: BTreeMap<String, BTreeMap<String, String>> =
        serde_json::from_str(&gantry_spec::lower(&set).unwrap().names.to_json()).unwrap();
    let mut shared: Vec<&str> = Vec::new();
    for (version, entries) in &names {
        for doc in set.documents.iter().filter(|d| d.api_version != *version) {
            for component in doc.schemas.keys() {
                let component = component.replace("--", "");
                shared.extend(
                    entries
                        .values()
                        .filter(|name| **name == component)
                        .map(String::as_str),
                );
            }
        }
    }
    // Until 0.15.0 a file's link permissions (2024.0, inline) and the
    // enterprise shared-link settings (2025.0 component) shipped as one
    // `SharedLinkPermissions`; the former is now `FileSharedLinkPermissions`.
    assert!(shared.is_empty(), "{shared:?}");
}
