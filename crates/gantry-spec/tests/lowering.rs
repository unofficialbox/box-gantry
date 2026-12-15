//! Schema → IR lowering semantics (the D-105 conventions).

use std::path::PathBuf;

use gantry_ir as ir;
use gantry_spec::{IngestError, Lowering, SpecSet};
use gantry_verify::scratch::ScratchDir;

/// Wrap `schemas` in a minimal valid document, write it, load it, lower it.
fn lower_schemas(schemas: serde_json::Value) -> Result<Lowering, IngestError> {
    let spec = serde_json::json!({
        "openapi": "3.0.2",
        "info": { "title": "Box Platform API", "version": "2024.0" },
        "paths": {
            "/files/{file_id}": {
                "get": {
                    "operationId": "get_files_id",
                    "x-box-tag": "files",
                    "parameters": [
                        { "name": "file_id", "in": "path", "required": true,
                          "schema": { "type": "string" } }
                    ]
                }
            }
        },
        "components": { "schemas": schemas }
    });
    let dir = ScratchDir::new("gantry-lowering-test");
    let file = dir.join("spec.json");
    std::fs::write(&file, serde_json::to_string_pretty(&spec).unwrap()).unwrap();
    let set = SpecSet::load(&[file])?;
    gantry_spec::lower(&set)
}

fn find<'p>(program: &'p ir::Program, name: &str) -> &'p ir::Decl {
    program
        .decls
        .iter()
        .find(|d| d.name.as_str() == name)
        .unwrap_or_else(|| panic!("no declaration named {name}"))
}

fn struct_decl(decl: &ir::Decl) -> &ir::StructDecl {
    let ir::DeclKind::Struct(s) = &decl.kind else {
        panic!("{} is not a struct: {:?}", decl.name.as_str(), decl.kind)
    };
    s
}

#[test]
fn wrapper_idiom_is_a_reference_not_a_new_type() {
    let lowering = lower_schemas(serde_json::json!({
        "FolderMini": { "type": "object", "properties": { "id": { "type": "string" } } },
        "Folder": {
            "type": "object",
            "properties": {
                "parent": {
                    "allOf": [
                        { "$ref": "#/components/schemas/FolderMini" },
                        { "description": "The parent folder.", "nullable": true }
                    ]
                }
            }
        }
    }))
    .unwrap();
    let folder = struct_decl(find(&lowering.program, "Folder"));
    let parent = &folder.fields[0];
    // The full tri-state (D-110): the key may be absent (not required)
    // AND the value may be an explicit null (annotation-part nullable) —
    // canonically Optional<Nullable<T>>. The type is the referenced decl,
    // not a synthesized wrapper.
    let ir::Type::Optional(nullable) = &parent.ty else {
        panic!("parent must be optional: {:?}", parent.ty)
    };
    let ir::Type::Nullable(inner) = &**nullable else {
        panic!("parent must be nullable: {nullable:?}")
    };
    let ir::Type::Decl(id) = **inner else {
        panic!("parent must reference FolderMini: {inner:?}")
    };
    assert_eq!(lowering.program.decl(id).name.as_str(), "FolderMini");
    assert_eq!(lowering.stats.synthesized, 0);
}

#[test]
fn all_of_composition_flattens_with_later_parts_overriding() {
    let lowering = lower_schemas(serde_json::json!({
        "Base": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "kind": { "type": "string" }
            },
            "required": ["id"]
        },
        "Extended": {
            "allOf": [
                { "$ref": "#/components/schemas/Base" },
                {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "boolean" },
                        "size": { "type": "integer" }
                    },
                    "required": ["size"]
                }
            ]
        }
    }))
    .unwrap();
    let extended = struct_decl(find(&lowering.program, "Extended"));
    let names: Vec<&str> = extended
        .fields
        .iter()
        .map(|f| f.wire_name.as_str())
        .collect();
    assert_eq!(names, ["id", "kind", "size"]);
    // `id` stays required (from Base), `size` is required (extension),
    // `kind` was overridden to boolean and stays optional.
    assert_eq!(extended.fields[0].ty, ir::Type::String);
    assert_eq!(
        extended.fields[1].ty,
        ir::Type::Optional(Box::new(ir::Type::Bool))
    );
    assert_eq!(extended.fields[2].ty, ir::Type::Int64);
}

#[test]
fn one_of_with_type_constants_is_discriminated() {
    let lowering = lower_schemas(serde_json::json!({
        "File": {
            "type": "object",
            "properties": { "type": { "type": "string", "enum": ["file"] } }
        },
        "Folder": {
            "type": "object",
            "properties": { "type": { "type": "string", "enum": ["folder"] } }
        },
        "Item": {
            "oneOf": [
                { "$ref": "#/components/schemas/File" },
                { "$ref": "#/components/schemas/Folder" }
            ]
        }
    }))
    .unwrap();
    let ir::DeclKind::Union(union) = &find(&lowering.program, "Item").kind else {
        panic!("Item must be a union")
    };
    assert_eq!(union.discriminator.as_deref(), Some("type"));
    let values: Vec<Option<&str>> = union
        .variants
        .iter()
        .map(|v| v.discriminator_value.as_deref())
        .collect();
    assert_eq!(values, [Some("file"), Some("folder")]);
    assert_eq!(lowering.stats.discriminated_unions, 1);
}

#[test]
fn one_of_without_type_constants_is_structural() {
    let lowering = lower_schemas(serde_json::json!({
        "A": { "type": "object", "properties": { "a": { "type": "string" } } },
        "B": { "type": "object", "properties": { "b": { "type": "string" } } },
        "Either": {
            "oneOf": [
                { "$ref": "#/components/schemas/A" },
                { "$ref": "#/components/schemas/B" }
            ]
        }
    }))
    .unwrap();
    let ir::DeclKind::Union(union) = &find(&lowering.program, "Either").kind else {
        panic!("Either must be a union")
    };
    assert_eq!(union.discriminator, None);
    assert!(
        union
            .variants
            .iter()
            .all(|v| v.discriminator_value.is_none())
    );
    assert_eq!(lowering.stats.discriminated_unions, 0);
}

/// OpenAPI 3.0 has no way to write `nullable: true` alongside a sibling
/// `$ref` (siblings of `$ref` are ignored), so specs fake a nullable
/// reference with `oneOf: [ {$ref: X}, <null-only schema> ]` — a two-variant
/// union neither `type_const` can discriminate. Left to `lower_union`, that
/// becomes a synthesized structural union (which every backend then
/// collapses to an opaque JSON blob) named `{owner}{field}`, exactly the
/// name a real top-level schema of the same shape already claims —
/// reproducing the real-world `EnterpriseConfigurationSecurity2` bug this
/// test is modeled on. Recognizing the idiom must resolve straight to
/// `Nullable(Decl(X))`, synthesizing nothing and claiming no name.
#[test]
fn nullable_ref_via_one_of_is_a_reference_not_a_synthesized_union() {
    let lowering = lower_schemas(serde_json::json!({
        "Thing": { "type": "object", "properties": { "id": { "type": "string" } } },
        // Shares the exact name `Owner`'s own `thing` field would otherwise
        // synthesize — present to prove the idiom claims no name at all,
        // not just a non-colliding one.
        "OwnerThing": { "type": "object", "properties": { "note": { "type": "string" } } },
        "Owner": {
            "type": "object",
            "properties": {
                "thing": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Thing" },
                        { "type": "object", "nullable": true, "additionalProperties": false }
                    ]
                }
            }
        }
    }))
    .unwrap();
    let owner = struct_decl(find(&lowering.program, "Owner"));
    let thing = &owner.fields[0];
    let ir::Type::Optional(nullable) = &thing.ty else {
        panic!("thing must be optional: {:?}", thing.ty)
    };
    let ir::Type::Nullable(inner) = &**nullable else {
        panic!("thing must be nullable: {nullable:?}")
    };
    let ir::Type::Decl(id) = **inner else {
        panic!("thing must reference Thing: {inner:?}")
    };
    assert_eq!(lowering.program.decl(id).name.as_str(), "Thing");
    // `OwnerThing` keeps its own name — the idiom never contended for it.
    assert_eq!(
        find(&lowering.program, "OwnerThing").name.as_str(),
        "OwnerThing"
    );
    assert_eq!(lowering.stats.synthesized, 0);
    assert_eq!(lowering.stats.unions, 0);
}

/// The idiom can also be a *named* top-level component schema — not just
/// an inline field type — e.g. a schema that's nothing but a nullable
/// reference to another schema. `lower_named` must recognize it too,
/// before routing to `lower_union`, and emit an alias rather than a
/// synthesized structural union.
#[test]
fn nullable_ref_via_named_one_of_is_an_alias_not_a_union() {
    let lowering = lower_schemas(serde_json::json!({
        "Thing": { "type": "object", "properties": { "id": { "type": "string" } } },
        "MaybeThing": {
            "oneOf": [
                { "$ref": "#/components/schemas/Thing" },
                { "type": "object", "nullable": true, "additionalProperties": false }
            ]
        }
    }))
    .unwrap();
    let maybe_thing = find(&lowering.program, "MaybeThing");
    let ir::DeclKind::Alias(ty) = &maybe_thing.kind else {
        panic!("MaybeThing must be an alias: {:?}", maybe_thing.kind)
    };
    let ir::Type::Nullable(inner) = ty else {
        panic!("MaybeThing must be nullable: {ty:?}")
    };
    let ir::Type::Decl(id) = **inner else {
        panic!("MaybeThing must reference Thing: {inner:?}")
    };
    assert_eq!(lowering.program.decl(id).name.as_str(), "Thing");
    assert_eq!(lowering.stats.unions, 0);
}

/// Same idiom, `anyOf` instead of `oneOf` — Box specs use both
/// combinators for it interchangeably.
#[test]
fn nullable_ref_via_any_of_is_recognized_too() {
    let lowering = lower_schemas(serde_json::json!({
        "Thing": { "type": "object", "properties": { "id": { "type": "string" } } },
        "Owner": {
            "type": "object",
            "properties": {
                "thing": {
                    "anyOf": [
                        { "$ref": "#/components/schemas/Thing" },
                        { "type": "object", "nullable": true, "additionalProperties": false }
                    ]
                }
            }
        }
    }))
    .unwrap();
    let owner = struct_decl(find(&lowering.program, "Owner"));
    let thing = &owner.fields[0];
    let ir::Type::Optional(nullable) = &thing.ty else {
        panic!("thing must be optional: {:?}", thing.ty)
    };
    let ir::Type::Nullable(inner) = &**nullable else {
        panic!("thing must be nullable: {nullable:?}")
    };
    let ir::Type::Decl(id) = **inner else {
        panic!("thing must reference Thing: {inner:?}")
    };
    assert_eq!(lowering.program.decl(id).name.as_str(), "Thing");
    assert_eq!(lowering.stats.unions, 0);
}

/// Named `properties` alongside a non-`false`, non-absent
/// `additionalProperties` is the OpenAPI "typed fields + open extension"
/// idiom (D-196, modeled on the real-world `QueryResultEntry`: fixed `id`/
/// `type` fields plus arbitrary caller-requested metadata keys). Before
/// D-196, `lower_struct` read only `properties`, so the open bag was
/// silently discarded — every extra key the API actually returns vanished
/// with no error and no stat bump. It must now surface as `StructDecl.extra`
/// instead.
#[test]
fn named_properties_plus_open_additional_properties_keeps_the_extra_bag() {
    let lowering = lower_schemas(serde_json::json!({
        "Entry": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "type": { "type": "string" }
            },
            "required": ["id", "type"],
            "additionalProperties": {}
        }
    }))
    .unwrap();
    let entry = struct_decl(find(&lowering.program, "Entry"));
    let names: Vec<&str> = entry.fields.iter().map(|f| f.wire_name.as_str()).collect();
    assert_eq!(names, ["id", "type"]);
    assert_eq!(entry.extra, Some(ir::Type::JsonValue));
}

/// The `additionalProperties` half of the idiom can itself be a typed
/// schema (a `$ref`, not just a bare open `{}`) — the extra bag's value
/// type must be the referenced declaration, not degraded to raw JSON.
#[test]
fn named_properties_plus_typed_additional_properties_references_the_value_type() {
    let lowering = lower_schemas(serde_json::json!({
        "Metric": { "type": "object", "properties": { "count": { "type": "integer" } } },
        "Entry": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"],
            "additionalProperties": { "$ref": "#/components/schemas/Metric" }
        }
    }))
    .unwrap();
    let entry = struct_decl(find(&lowering.program, "Entry"));
    let ir::Type::Decl(id) = entry.extra.as_ref().expect("Entry must have an extra bag") else {
        panic!("extra must reference Metric: {:?}", entry.extra)
    };
    assert_eq!(lowering.program.decl(*id).name.as_str(), "Metric");
}

/// A schema with `additionalProperties` and *no* named `properties` at all
/// (a pure open map, e.g. the real-world `GenericSource`/`AiExtractResponse`)
/// still routes through `lower_struct` when it's a named top-level schema
/// (`lower_named`'s object dispatch doesn't distinguish "has named fields"
/// from "map-shaped"). D-196 fixes this case too, as a side effect of no
/// longer ignoring `additionalProperties` once inside `lower_struct`: zero
/// fields, but the extra bag is still captured instead of silently
/// vanishing into an empty, meaningless struct.
#[test]
fn pure_open_map_named_schema_keeps_the_extra_bag_too() {
    let lowering = lower_schemas(serde_json::json!({
        "Bag": { "type": "object", "additionalProperties": {} }
    }))
    .unwrap();
    let bag = struct_decl(find(&lowering.program, "Bag"));
    assert!(bag.fields.is_empty());
    assert_eq!(bag.extra, Some(ir::Type::JsonValue));
}

#[test]
fn enums_are_open_and_null_entries_encode_nullability() {
    let lowering = lower_schemas(serde_json::json!({
        "Thing": {
            "type": "object",
            "properties": {
                "role": { "type": "string", "enum": ["editor", "viewer", null] }
            },
            "required": ["role"]
        }
    }))
    .unwrap();
    let synthesized = find(&lowering.program, "ThingRole");
    let ir::DeclKind::Enum(decl) = &synthesized.kind else {
        panic!("ThingRole must be an enum")
    };
    assert_eq!(decl.values, ["editor", "viewer"]);
    assert_eq!(decl.extensibility, ir::Extensibility::Open);
    assert_eq!(lowering.stats.synthesized, 1);
    // The null entry marks the field nullable (D-110); required keeps it
    // from also being Optional.
    let thing = struct_decl(find(&lowering.program, "Thing"));
    assert!(
        matches!(&thing.fields[0].ty, ir::Type::Nullable(inner)
            if matches!(**inner, ir::Type::Decl(_))),
        "role must be Nullable(Decl): {:?}",
        thing.fields[0].ty
    );
}

#[test]
fn unresolved_refs_fail_loudly_with_a_location() {
    let err = lower_schemas(serde_json::json!({
        "Broken": {
            "type": "object",
            "properties": { "x": { "$ref": "#/components/schemas/DoesNotExist" } }
        }
    }))
    .unwrap_err();
    let IngestError::UnresolvedRef {
        location,
        reference,
        ..
    } = &err
    else {
        panic!("expected UnresolvedRef, got {err}")
    };
    assert_eq!(location, "components.schemas.Broken.properties.x");
    assert_eq!(reference, "#/components/schemas/DoesNotExist");
}

#[test]
fn synthesized_names_disambiguate_deterministically() {
    let lowering = lower_schemas(serde_json::json!({
        // The natural synthesized name for Widget.status is WidgetStatus —
        // which is already taken by a real schema.
        "WidgetStatus": { "type": "object", "properties": { "id": { "type": "string" } } },
        "Widget": {
            "type": "object",
            "properties": {
                "status": { "type": "string", "enum": ["on", "off"] }
            }
        }
    }))
    .unwrap();
    let ir::DeclKind::Enum(decl) = &find(&lowering.program, "WidgetStatus2").kind else {
        panic!("collision must produce WidgetStatus2 as an enum")
    };
    assert_eq!(decl.values, ["on", "off"]);
}

#[test]
fn deep_collisions_fall_back_to_the_real_ancestor_not_a_numeral() {
    // Two unrelated schemas each have a `fields.options` shape two levels
    // deep. Immediate-context naming reduces both to the same short name
    // (`FieldsOptions`) — a real D-127 collision, since the shapes differ.
    // `Alpha` is lowered first (map order) and keeps the short name; `Beta`
    // has a real ancestor to fall back on (`BetaFieldsOptions`) instead of
    // the meaningless `FieldsOptions2`.
    let lowering = lower_schemas(serde_json::json!({
        "Alpha": {
            "type": "object",
            "properties": {
                "fields": {
                    "type": "object",
                    "properties": {
                        "options": { "type": "object", "properties": { "id": { "type": "string" } } }
                    }
                }
            }
        },
        "Beta": {
            "type": "object",
            "properties": {
                "fields": {
                    "type": "object",
                    "properties": {
                        "options": { "type": "object", "properties": { "name": { "type": "string" } } }
                    }
                }
            }
        }
    }))
    .unwrap();
    assert!(
        !lowering
            .program
            .decls
            .iter()
            .any(|d| d.name.as_str() == "FieldsOptions2"),
        "a real ancestor was available; the numeral fallback must not fire"
    );
    let options = struct_decl(find(&lowering.program, "FieldsOptions"));
    assert_eq!(options.fields[0].wire_name, "id");
    let options2 = struct_decl(find(&lowering.program, "BetaFieldsOptions"));
    assert_eq!(options2.fields[0].wire_name, "name");
}

#[test]
fn parameter_ancestor_includes_the_parameter_itself() {
    // A synthesized parameter's own name is `owner + wire_name`
    // (`GetGadgetsPage`) — its ancestor fallback must match that exactly, not
    // just `owner` (`GetGadgets`), or a deep collision inside the parameter's
    // shape loses the parameter's own identity from its fallback name.
    // `GetGadgets.page.sort.direction` collides with an unrelated
    // `UnrelatedSortHolder.sort.direction` two levels deep; `GetGadgetsSortDirection`
    // (the buggy, `wire_name`-less ancestor) is pre-claimed by a real component
    // so the old bug would have been forced to a numeral instead.
    let spec = serde_json::json!({
        "openapi": "3.0.2",
        "info": { "title": "Box Platform API", "version": "2025.0" },
        "paths": {
            "/gadgets": {
                "get": {
                    "operationId": "get_gadgets",
                    "x-box-tag": "unrelated",
                    "parameters": [{
                        "name": "page", "in": "query", "required": false,
                        "schema": {
                            "type": "object",
                            "properties": {
                                "sort": {
                                    "type": "object",
                                    "properties": {
                                        "direction": { "type": "string", "enum": ["up", "down"] }
                                    }
                                }
                            }
                        }
                    }]
                }
            }
        },
        "components": {
            "schemas": {
                "UnrelatedSortHolder": {
                    "type": "object",
                    "properties": {
                        "sort": {
                            "type": "object",
                            "properties": {
                                "direction": { "type": "string", "enum": ["asc", "desc"] }
                            }
                        }
                    }
                },
                "GetGadgetsSortDirection": {
                    "type": "object",
                    "properties": { "id": { "type": "string" } }
                }
            }
        }
    });
    let dir = ScratchDir::new("gantry-param-ancestor-test");
    let file = dir.join("spec.json");
    std::fs::write(&file, serde_json::to_string_pretty(&spec).unwrap()).unwrap();
    let lowering = gantry_spec::lower(&SpecSet::load(&[file]).unwrap()).unwrap();
    assert!(
        !lowering
            .program
            .decls
            .iter()
            .any(|d| d.name.as_str().starts_with("SortDirection2")),
        "the parameter's own seed was available; the numeral fallback must not fire"
    );
    let enum_decl = find(&lowering.program, "GetGadgetsPageSortDirection");
    let ir::DeclKind::Enum(decl) = &enum_decl.kind else {
        panic!("expected an enum: {:?}", enum_decl.kind)
    };
    assert_eq!(decl.values, ["up", "down"]);
}

#[test]
fn identical_inline_shapes_dedupe_to_one_declaration() {
    // D-127: two inline objects with the same structure collapse to a single
    // synthesized decl; both fields reference it. The repeated `{id}` refs
    // that pepper Box request bodies become one shared type, not N copies.
    let lowering = lower_schemas(serde_json::json!({
        "Thing": {
            "type": "object",
            "properties": {
                "parent": { "type": "object", "properties": { "id": { "type": "string" } } },
                "child":  { "type": "object", "properties": { "id": { "type": "string" } } },
                "other":  { "type": "object", "properties": { "name": { "type": "string" } } }
            }
        }
    }))
    .unwrap();
    // `parent` and `child` share a shape → one synthesized struct; `other`
    // differs → a second. Two synthesized total, not three.
    assert_eq!(lowering.stats.synthesized, 2);
    let thing = struct_decl(find(&lowering.program, "Thing"));
    let decl_id = |field: &ir::Field| -> ir::DeclId {
        // Fields are optional (not required), so unwrap the Optional wrapper.
        let ty = if let ir::Type::Optional(inner) = &field.ty {
            inner.as_ref()
        } else {
            &field.ty
        };
        let ir::Type::Decl(id) = ty else {
            panic!("inline object must be a Decl: {ty:?}")
        };
        *id
    };
    let parent = decl_id(&thing.fields[0]);
    let child = decl_id(&thing.fields[1]);
    let other = decl_id(&thing.fields[2]);
    assert_eq!(parent, child, "identical inline shapes share one decl");
    assert_ne!(parent, other, "a different shape is a distinct decl");
}

#[test]
fn nested_inline_names_use_immediate_context_not_the_full_ancestry() {
    // Deeply-nested inline objects must be named from their immediate parent
    // + leaf (2 segments), never the accumulated path — the box-node-sdk
    // failure mode that produced 100+ char identifiers. Here the deepest
    // enum is `StaticConfigClassification`, NOT
    // `OuterDataStaticConfigClassification`.
    let lowering = lower_schemas(serde_json::json!({
        "Outer": {
            "type": "object",
            "properties": {
                "data": {
                    "type": "object",
                    "properties": {
                        "static_config": {
                            "type": "object",
                            "properties": {
                                "classification": { "type": "string", "enum": ["a", "b"] }
                            }
                        }
                    }
                }
            }
        }
    }))
    .unwrap();
    // Each level is its parent's leaf + its own leaf.
    let _ = find(&lowering.program, "OuterData");
    let _ = find(&lowering.program, "DataStaticConfig");
    let ir::DeclKind::Enum(decl) = &find(&lowering.program, "StaticConfigClassification").kind
    else {
        panic!("the deepest inline enum must be StaticConfigClassification")
    };
    assert_eq!(decl.values, ["a", "b"]);
    // The full-ancestry name must NOT exist.
    assert!(
        lowering
            .program
            .decls
            .iter()
            .all(|d| d.name.as_str() != "OuterDataStaticConfigClassification"),
        "immediate-context naming must not emit the full-ancestry name"
    );
}

#[test]
fn versioned_schemas_merge_into_one_namespace() {
    // D-190: a schema name shared across versions collapses into a single
    // `schemas` namespace as one superset type — there is no `schemas::v2025_0`
    // module, and a field only some versions declare becomes optional so both
    // versions' payloads round-trip.
    let dir = ScratchDir::new("gantry-lowering-versioned");
    let mut files: Vec<PathBuf> = Vec::new();
    // Base (2024.0) requires just `id`; 2025.0 also requires `name`.
    let widgets = [
        (
            "2024.0",
            serde_json::json!({ "id": { "type": "string" } }),
            vec!["id"],
        ),
        (
            "2025.0",
            serde_json::json!({ "id": { "type": "string" }, "name": { "type": "string" } }),
            vec!["id", "name"],
        ),
    ];
    for (version, properties, required) in widgets {
        let spec = serde_json::json!({
            "openapi": "3.0.2",
            "info": { "title": "Box Platform API", "version": version },
            "paths": {},
            "components": { "schemas": {
                "Widget": { "type": "object", "properties": properties, "required": required }
            } }
        });
        let file = dir.join(format!("{version}.json"));
        std::fs::write(&file, serde_json::to_string(&spec).unwrap()).unwrap();
        files.push(file);
    }
    let lowering = gantry_spec::lower(&SpecSet::load(&files).unwrap()).unwrap();

    // Exactly one `Widget`, in the single `schemas` module — no version segment.
    let widgets: Vec<&ir::Decl> = lowering
        .program
        .decls
        .iter()
        .filter(|d| d.name.as_str() == "Widget")
        .collect();
    assert_eq!(widgets.len(), 1, "the two Widgets merge into one");
    assert_eq!(widgets[0].module.0.len(), 1, "no version module segment");
    assert_eq!(widgets[0].module.0[0].as_str(), "schemas");
    assert!(
        lowering
            .program
            .decls
            .iter()
            .all(|d| d.module.0.len() == 1 && d.module.0[0].as_str() == "schemas"),
        "every schema lands in the single `schemas` namespace"
    );

    // `id` (required in both) stays required; `name` (only 2025.0) is optional.
    let ir::DeclKind::Struct(widget) = &widgets[0].kind else {
        panic!("Widget is a struct")
    };
    let field = |wire: &str| widget.fields.iter().find(|f| f.wire_name == wire).unwrap();
    assert!(
        !matches!(field("id").ty, ir::Type::Optional(_)),
        "id is required in every version"
    );
    assert!(
        matches!(field("name").ty, ir::Type::Optional(_)),
        "name, only in 2025.0, becomes optional in the superset"
    );
}

#[test]
fn incompatible_versioned_schemas_are_a_loud_error() {
    // D-190 / NF-1: when a shared field carries genuinely different types across
    // versions the superset cannot be formed, so the merge fails loudly rather
    // than silently picking one version's shape.
    let dir = ScratchDir::new("gantry-lowering-conflict");
    let mut files: Vec<PathBuf> = Vec::new();
    let widgets = [
        (
            "2024.0",
            serde_json::json!({ "count": { "type": "string" } }),
        ),
        (
            "2025.0",
            serde_json::json!({ "count": { "type": "integer", "format": "int64" } }),
        ),
    ];
    for (version, properties) in widgets {
        let spec = serde_json::json!({
            "openapi": "3.0.2",
            "info": { "title": "Box Platform API", "version": version },
            "paths": {},
            "components": { "schemas": {
                "Widget": { "type": "object", "properties": properties }
            } }
        });
        let file = dir.join(format!("{version}.json"));
        std::fs::write(&file, serde_json::to_string(&spec).unwrap()).unwrap();
        files.push(file);
    }
    let err = gantry_spec::lower(&SpecSet::load(&files).unwrap()).unwrap_err();
    assert!(
        matches!(err, IngestError::SchemaVersionConflict { .. }),
        "expected a loud version-merge conflict, got {err:?}"
    );
}

/// Wrap `paths` (and optional shared parameters) in a minimal document.
fn lower_paths(
    paths: serde_json::Value,
    parameters: serde_json::Value,
) -> Result<Lowering, IngestError> {
    let spec = serde_json::json!({
        "openapi": "3.0.2",
        "info": { "title": "Box Platform API", "version": "2025.0" },
        "paths": paths,
        "components": { "schemas": {}, "parameters": parameters }
    });
    let dir = ScratchDir::new("gantry-op-test");
    let file = dir.join("spec.json");
    std::fs::write(&file, serde_json::to_string_pretty(&spec).unwrap()).unwrap();
    gantry_spec::lower(&SpecSet::load(&[file])?)
}

#[test]
fn method_names_are_shortened_and_collisions_fall_back() {
    // D-126: drop the manager-tag echo and opaque id handles, map the HTTP
    // verb (`get`→`get`, `post`→`create`, …), a trailing id → `ById`, interior
    // ids drop. A one-vs-two-`{id}` collision falls back to keeping both ids.
    let lowering = lower_paths(
        serde_json::json!({
            "/files/{file_id}": {
                "get": { "operationId": "get_files_id", "x-box-tag": "files",
                    "parameters": [{"name":"file_id","in":"path","required":true,
                        "schema":{"type":"string"}}],
                    "responses": { "204": {} } }
            },
            "/files/{file_id}/copy": {
                "post": { "operationId": "post_files_id_copy", "x-box-tag": "files",
                    "parameters": [{"name":"file_id","in":"path","required":true,
                        "schema":{"type":"string"}}],
                    "responses": { "204": {} } }
            },
            "/metadata_taxonomies/{scope}/{id}": {
                "get": { "operationId": "get_metadata_taxonomies_id_id",
                    "x-box-tag": "metadata_taxonomies",
                    "parameters": [
                        {"name":"scope","in":"path","required":true,"schema":{"type":"string"}},
                        {"name":"id","in":"path","required":true,"schema":{"type":"string"}}],
                    "responses": { "204": {} } }
            },
            "/metadata_taxonomies/{id}": {
                "get": { "operationId": "get_metadata_taxonomies_id",
                    "x-box-tag": "metadata_taxonomies",
                    "parameters": [{"name":"id","in":"path","required":true,
                        "schema":{"type":"string"}}],
                    "responses": { "204": {} } }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap();
    let names_for = |manager: &str| -> Vec<String> {
        lowering
            .program
            .operations
            .iter()
            .filter(|o| o.manager.as_str() == manager)
            .map(|o| o.name.as_str().to_string())
            .collect()
    };
    // files: GET by id → `get` (the redundant trailing `ById` drops when it
    // isn't needed to disambiguate, D-189); POST .../copy → `copy` (the curated
    // action verb `copy` leads, the HTTP verb drops, D-126).
    let files_ops = names_for("files");
    assert!(files_ops.contains(&"get".to_string()), "{files_ops:?}");
    assert!(files_ops.contains(&"copy".to_string()), "{files_ops:?}");
    // metadata_taxonomies: the one-id and two-id GETs both want the terse `get`;
    // the collision keeps them distinct — one stays `get`, the other falls back
    // to the `…ById` form (which one depends on spec order).
    let tax = names_for("metadata_taxonomies");
    assert_eq!(tax.len(), 2, "{tax:?}");
    assert!(tax.contains(&"get".to_string()), "{tax:?}");
    assert!(
        tax[0] != tax[1],
        "the collision must stay distinct: {tax:?}"
    );
    assert!(
        tax.iter().all(|n| n.starts_with("get")),
        "both target-by-id names share the `get` prefix: {tax:?}"
    );
}

#[test]
fn custom_action_verbs_lead_the_method_name() {
    // A curated action verb that trails the operationId leads the method name
    // (the HTTP verb drops); the `:` custom-method separator is split like
    // `_`, so `levels:append` yields the `append` action token.
    let lowering = lower_paths(
        serde_json::json!({
            "/ai/ask": {
                "post": { "operationId": "post_ai_ask", "x-box-tag": "ai",
                    "responses": { "204": {} } }
            },
            "/metadata_taxonomies/{scope}/{id}/levels": {
                "post": { "operationId": "post_metadata_taxonomies_id_id_levels:append",
                    "x-box-tag": "metadata_taxonomies",
                    "parameters": [
                        {"name":"scope","in":"path","required":true,"schema":{"type":"string"}},
                        {"name":"id","in":"path","required":true,"schema":{"type":"string"}}],
                    "responses": { "204": {} } }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap();
    let name_of = |manager: &str| {
        lowering
            .program
            .operations
            .iter()
            .find(|o| o.manager.as_str() == manager)
            .map(|o| o.name.as_str().to_string())
            .unwrap()
    };
    // `post_ai_ask` → the action `ask` leads, no HTTP verb: `ask`.
    assert_eq!(name_of("ai"), "ask");
    // `..._levels:append` → action `append` leads, interior ids drop, the
    // `levels` sub-resource stays: `append_levels`.
    assert_eq!(name_of("metadata_taxonomies"), "append_levels");
}

#[test]
fn variation_and_version_suffix_become_structure() {
    let lowering = lower_paths(
        serde_json::json!({
            "/oauth2/token": {
                "post": {
                    "operationId": "post_oauth2_token_v2025.0", "x-box-tag": "authorization",
                    "responses": { "200": { "content": { "application/json": {} } } }
                }
            },
            "/oauth2/token#refresh": {
                "post": {
                    "operationId": "post_oauth2_token#refresh", "x-box-tag": "authorization",
                    "servers": [ { "url": "https://api.box.com" } ],
                    "responses": { "204": {} }
                }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap();
    let ops = &lowering.program.operations;
    assert_eq!(ops.len(), 2);
    // `_v2025.0` stripped (the document already carries the version);
    // `#refresh` split into structured variation data. The method name maps
    // the HTTP verb to a semantic one (`post`→`create`, D-126); the two share
    // a name but differ by variation, so they don't collide.
    assert_eq!(ops[0].name.as_str(), "create_oauth2_token");
    assert_eq!(ops[0].variation, None);
    assert_eq!(ops[0].base_url, ir::BaseUrl::Api);
    assert_eq!(ops[1].name.as_str(), "create_oauth2_token");
    assert_eq!(ops[1].variation.as_ref().unwrap().as_str(), "refresh");
    assert_eq!(ops[1].base_url, ir::BaseUrl::ApiRoot);
    // The `#` fragment is not part of the request path.
    assert_eq!(
        ops[1].path,
        vec![
            ir::PathSegment::Literal("oauth2".into()),
            ir::PathSegment::Literal("token".into())
        ]
    );
    assert_eq!(ops[1].response, ir::ResponseShape::None);
}

#[test]
fn params_resolve_including_component_refs() {
    let lowering = lower_paths(
        serde_json::json!({
            "/files/{file_id}": {
                "get": {
                    "operationId": "get_files_id", "x-box-tag": "files",
                    "parameters": [
                        { "name": "file_id", "in": "path", "required": true,
                          "schema": { "type": "string" } },
                        { "name": "fields", "in": "query",
                          "schema": { "type": "array", "items": { "type": "string" } } },
                        { "$ref": "#/components/parameters/boxapi" }
                    ],
                    "responses": { "200": { "content": { "application/json": {
                        "schema": { "type": "object", "properties": { "id": { "type": "string" } } }
                    } } } }
                }
            }
        }),
        serde_json::json!({
            "boxapi": { "name": "boxapi", "in": "header", "schema": { "type": "string" } }
        }),
    )
    .unwrap();
    let op = &lowering.program.operations[0];
    let kinds: Vec<(&str, ir::ParamLocation)> = op
        .params
        .iter()
        .map(|p| (p.wire_name.as_str(), p.location))
        .collect();
    assert_eq!(
        kinds,
        [
            ("file_id", ir::ParamLocation::Path),
            ("fields", ir::ParamLocation::Query),
            ("boxapi", ir::ParamLocation::Header)
        ]
    );
    // Path params are bare; optional query params wrap in Optional.
    assert_eq!(op.params[0].ty, ir::Type::String);
    assert_eq!(
        op.params[1].ty,
        ir::Type::Optional(Box::new(ir::Type::List(Box::new(ir::Type::String))))
    );
    assert_eq!(
        op.path,
        vec![
            ir::PathSegment::Literal("files".into()),
            ir::PathSegment::Parameter(ir::Identifier::new("file_id").unwrap())
        ]
    );
}

#[test]
fn composite_path_segments_parse_into_parts() {
    let lowering = lower_paths(
        serde_json::json!({
            "/files/{file_id}/thumbnail.{extension}": {
                "get": {
                    "operationId": "get_files_id_thumbnail_id", "x-box-tag": "files",
                    "parameters": [
                        { "name": "file_id", "in": "path", "required": true,
                          "schema": { "type": "string" } },
                        { "name": "extension", "in": "path", "required": true,
                          "schema": { "type": "string" } }
                    ],
                    "responses": {
                        "200": { "content": { "image/png": {} } },
                        "202": {},
                        "302": {}
                    }
                }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap();
    let op = &lowering.program.operations[0];
    assert_eq!(
        op.path[2],
        ir::PathSegment::Composite(vec![
            ir::PathPart::Literal("thumbnail.".into()),
            ir::PathPart::Parameter(ir::Identifier::new("extension").unwrap())
        ])
    );
    // 200 image/png beats the content-free 202/302: binary download.
    assert_eq!(op.response, ir::ResponseShape::Binary);
}

#[test]
fn redirect_only_success_is_a_redirect() {
    let lowering = lower_paths(
        serde_json::json!({
            "/gone": {
                "get": {
                    "operationId": "get_gone", "x-box-tag": "files",
                    "responses": { "302": {} }
                }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap();
    assert_eq!(
        lowering.program.operations[0].response,
        ir::ResponseShape::Redirect
    );
}

#[test]
fn undeclared_path_parameter_fails_loudly() {
    let err = lower_paths(
        serde_json::json!({
            "/files/{file_id}": {
                "get": {
                    "operationId": "get_files_id", "x-box-tag": "files",
                    "responses": { "204": {} }
                }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("{file_id}") && err.to_string().contains("no declaration"),
        "{err}"
    );
}

#[test]
fn mismatched_version_marker_fails_loudly() {
    let err = lower_paths(
        serde_json::json!({
            "/widgets": {
                "get": {
                    "operationId": "get_widgets_v2099.0", "x-box-tag": "widgets",
                    "responses": { "204": {} }
                }
            }
        }),
        serde_json::json!({}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("version marker"), "{err}");
}

#[test]
fn component_named_request_is_rejected() {
    // The bare names `Request`/`Response` are reserved for the runtime HTTP
    // envelope; a component schema that claims one would shadow it. Fail loudly
    // rather than emit a colliding SDK.
    let err = lower_schemas(serde_json::json!({
        "Request": { "type": "object", "properties": { "id": { "type": "string" } } }
    }))
    .unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("spec.json")
            && message.contains("components.schemas.Request")
            && message.contains("\"Request\"")
            && message.contains("reserved"),
        "{err}"
    );
}

#[test]
fn component_named_response_is_rejected() {
    let err = lower_schemas(serde_json::json!({
        "Response": { "type": "object", "properties": { "id": { "type": "string" } } }
    }))
    .unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("spec.json")
            && message.contains("components.schemas.Response")
            && message.contains("\"Response\"")
            && message.contains("reserved"),
        "{err}"
    );
}

/// A field whose duplicate-word seam collapses onto a sibling's name
/// (`Group.group_type` → `GroupType`, already taken by `Group.type`) falls
/// back to the literal, uncollapsed spelling — the dropped word is exactly the
/// structure that tells the two apart — never a numeral (`GroupType2`).
#[test]
fn a_seam_collapse_collision_keeps_the_seam_not_a_numeral() {
    let lowering = lower_schemas(serde_json::json!({
        "Group": {
            "type": "object",
            "properties": {
                "type": { "type": "string", "enum": ["group"] },
                "group_type": { "type": "string", "enum": ["managed_group", "all_users_group"] }
            }
        },
        "Watermark": {
            "type": "object",
            "properties": {
                "watermark": { "type": "object", "properties": { "created_at": { "type": "string" } } }
            }
        }
    }))
    .unwrap();
    let program = &lowering.program;
    let field_type = |owner: &str, wire: &str| {
        let field = struct_decl(find(program, owner))
            .fields
            .iter()
            .find(|f| f.wire_name == wire)
            .unwrap_or_else(|| panic!("{owner} has no field {wire}"));
        let ir::Type::Optional(inner) = &field.ty else {
            panic!("{owner}.{wire} is optional")
        };
        let ir::Type::Decl(id) = inner.as_ref() else {
            panic!("{owner}.{wire} is a synthesized decl")
        };
        program.decl(*id).name.as_str().to_string()
    };
    assert_eq!(field_type("Group", "type"), "GroupType");
    assert_eq!(field_type("Group", "group_type"), "GroupGroupType");
    // The collapse can consume the whole suffix — `Watermark` + `Watermark`
    // collides with the component itself.
    assert_eq!(field_type("Watermark", "watermark"), "WatermarkWatermark");
}

/// Write a one-document spec (and optionally a `names.lock` beside it) into a
/// fresh directory and load it.
fn load_with_lock(tag: &str, schemas: serde_json::Value, lock: Option<&str>) -> SpecSet {
    let spec = serde_json::json!({
        "openapi": "3.0.2",
        "info": { "title": "Box Platform API", "version": "2024.0" },
        "paths": {},
        "components": { "schemas": schemas }
    });
    let dir = ScratchDir::new(&format!("gantry-lock-test-{tag}"));
    std::fs::write(dir.join("spec.json"), spec.to_string()).unwrap();
    if let Some(lock) = lock {
        std::fs::write(dir.join(gantry_spec::NAMES_LOCK_FILE), lock).unwrap();
    }
    SpecSet::load(&[dir.join("spec.json")]).unwrap()
}

fn file_type_enum() -> serde_json::Value {
    serde_json::json!({ "type": "string", "enum": ["file"] })
}

fn type_decl_name(lowering: &Lowering, owner: &str) -> String {
    let field = &struct_decl(find(&lowering.program, owner)).fields[0];
    let ir::Type::Optional(inner) = &field.ty else {
        panic!("{owner}.type is optional")
    };
    let ir::Type::Decl(id) = inner.as_ref() else {
        panic!("{owner}.type is a synthesized decl")
    };
    lowering.program.decl(*id).name.as_str().to_string()
}

/// The refresh that motivated the lock: an identical inline shape added
/// *earlier* than an existing one would take over the shared declaration's
/// name. With the lock, the existing name holds and the newcomer shares it.
#[test]
fn the_names_lock_keeps_a_shared_shape_name_when_an_earlier_twin_appears() {
    let before = serde_json::json!({
        "NotesConvertResponse": { "type": "object", "properties": { "type": file_type_enum() } }
    });
    let lock = gantry_spec::lower(&load_with_lock("before", before, None))
        .unwrap()
        .names
        .to_json();
    assert!(lock.contains("\"NotesConvertResponseType\""), "{lock}");

    let after = serde_json::json!({
        "FileReference": { "type": "object", "properties": { "type": file_type_enum() } },
        "NotesConvertResponse": { "type": "object", "properties": { "type": file_type_enum() } }
    });
    let unlocked =
        gantry_spec::lower(&load_with_lock("after-unlocked", after.clone(), None)).unwrap();
    assert_eq!(
        type_decl_name(&unlocked, "NotesConvertResponse"),
        "FileReferenceType"
    );

    let set = load_with_lock("after-locked", after, Some(&lock));
    let locked = gantry_spec::lower(&set).unwrap();
    assert_eq!(
        type_decl_name(&locked, "NotesConvertResponse"),
        "NotesConvertResponseType"
    );
    assert_eq!(
        type_decl_name(&locked, "FileReference"),
        "NotesConvertResponseType"
    );

    // The group's minting location moved, so the lock reports drift until
    // it's regenerated — the name itself didn't change.
    let drift = set.names_lock.as_ref().unwrap().drift(&locked.names);
    assert_eq!((drift.added, drift.removed, drift.renamed), (1, 1, 0));
    let regenerated = set.names_lock.as_ref().unwrap().updated_with(&locked.names);
    assert!(regenerated.drift(&locked.names).is_clean());
}

/// A locked name already taken in its document (Box added a component by that
/// name) is loud, never a silent numeral.
#[test]
fn a_locked_name_that_is_taken_is_a_collision() {
    let lock =
        r#"{ "2024.0": { "components.schemas.NotesConvertResponse.properties.type": "Taken" } }"#;
    let set = load_with_lock(
        "collision",
        serde_json::json!({
            "Taken": { "type": "object", "properties": {} },
            "NotesConvertResponse": { "type": "object", "properties": { "type": file_type_enum() } }
        }),
        Some(lock),
    );
    let err = gantry_spec::lower(&set).unwrap_err();
    assert!(matches!(&err, IngestError::LockCollision { .. }), "{err}");
}

/// The lock is part of the input: it moves the spec fingerprint (NF-7).
#[test]
fn the_names_lock_is_part_of_the_fingerprint() {
    let schemas = serde_json::json!({
        "NotesConvertResponse": { "type": "object", "properties": { "type": file_type_enum() } }
    });
    let plain = load_with_lock("fp-plain", schemas.clone(), None);
    let locked = load_with_lock("fp-locked", schemas, Some(r#"{ "2024.0": {} }"#));
    assert!(plain.names_lock.is_none() && locked.names_lock.is_some());
    assert_ne!(plain.fingerprint(), locked.fingerprint());
}

/// Load one document per `(version, paths, schemas)`, with an optional lock.
fn load_versions(
    tag: &str,
    documents: &[(&str, serde_json::Value, serde_json::Value)],
    lock: Option<&str>,
) -> SpecSet {
    let dir = ScratchDir::new(&format!("gantry-namesake-test-{tag}"));
    let mut files = Vec::new();
    for (version, paths, schemas) in documents {
        let spec = serde_json::json!({
            "openapi": "3.0.2",
            "info": { "title": "Box Platform API", "version": version },
            "paths": paths,
            "components": { "schemas": schemas }
        });
        let file = dir.join(format!("{version}.json"));
        std::fs::write(&file, spec.to_string()).unwrap();
        files.push(file);
    }
    if let Some(lock) = lock {
        std::fs::write(dir.join(gantry_spec::NAMES_LOCK_FILE), lock).unwrap();
    }
    SpecSet::load(&files).unwrap()
}

/// `GET /{tag}` with one inline `sort` enum.
fn sorted_list(tag: &str, version_suffix: &str, values: &[&str]) -> serde_json::Value {
    let path = format!("/{tag}");
    serde_json::json!({ path: { "get": {
        "operationId": format!("get_{tag}{version_suffix}"),
        "x-box-tag": tag,
        "parameters": [{ "name": "sort", "in": "query",
            "schema": { "type": "string", "enum": values } }]
    } } })
}

fn enum_values<'l>(lowering: &'l Lowering, name: &str) -> &'l [String] {
    let ir::DeclKind::Enum(decl) = &find(&lowering.program, name).kind else {
        panic!("{name} is an enum")
    };
    &decl.values
}

/// The AI Sessions refresh: `/search` and `/ai_sessions` both shorten to
/// `GetSort`, and the version merge offered each the other's values.
#[test]
fn unrelated_synthesized_namesakes_stay_apart_across_versions() {
    let none = serde_json::json!({});
    let documents = [
        (
            "2024.0",
            sorted_list("search", "", &["modified_at", "relevance"]),
            none.clone(),
        ),
        (
            "2026.0",
            sorted_list("ai_sessions", "_v2026.0", &["created_at", "name"]),
            none,
        ),
    ];
    let lowering = gantry_spec::lower(&load_versions("apart", &documents, None)).unwrap();
    assert_eq!(
        enum_values(&lowering, "GetSort"),
        ["modified_at", "relevance"]
    );
    assert_eq!(
        enum_values(&lowering, "GetAiSessionsSort"),
        ["created_at", "name"]
    );

    // The lock records the fuller name, and lowering with it is stable.
    let lock = lowering.names.to_json();
    let locked = gantry_spec::lower(&load_versions("relock", &documents, Some(&lock))).unwrap();
    assert_eq!(locked.names, lowering.names);

    // A name already published as merged stays merged: the lock wins.
    let merged = lock.replace("GetAiSessionsSort", "GetSort");
    let kept = gantry_spec::lower(&load_versions("kept", &documents, Some(&merged))).unwrap();
    assert_eq!(
        enum_values(&kept, "GetSort"),
        ["modified_at", "relevance", "created_at", "name"]
    );
}

/// What D-190 is for still merges: identical shapes, and one schema's field
/// revised between versions.
#[test]
fn related_synthesized_namesakes_still_merge_across_versions() {
    let widget = |values: &[&str]| {
        serde_json::json!({ "Widget": { "type": "object", "properties": {
            "status": { "type": "string", "enum": values }
        } } })
    };
    let lowering = gantry_spec::lower(&load_versions(
        "merge",
        &[
            (
                "2024.0",
                sorted_list("search", "", &["asc", "desc"]),
                widget(&["on"]),
            ),
            (
                "2026.0",
                sorted_list("hubs", "_v2026.0", &["desc", "asc"]),
                widget(&["on", "off"]),
            ),
        ],
        None,
    ))
    .unwrap();
    assert_eq!(enum_values(&lowering, "GetSort"), ["asc", "desc"]);
    assert_eq!(enum_values(&lowering, "WidgetStatus"), ["on", "off"]);
    assert_eq!(lowering.program.decls.len(), 3);
}

/// Splitting a nested type exposes its parent, which then has to split too
/// rather than fail the merge.
#[test]
fn an_unrelated_parent_splits_with_its_nested_type() {
    let paths = |tag: &str, suffix: &str, value: &str| {
        let path = format!("/{tag}");
        serde_json::json!({ path: { "get": {
            "operationId": format!("get_{tag}{suffix}"),
            "x-box-tag": tag,
            "responses": { "200": { "description": "", "content": { "application/json": {
                "schema": { "type": "object", "properties": {
                    "state": { "type": "string", "enum": [value] }
                } } } } } }
        } } })
    };
    let none = serde_json::json!({});
    let lowering = gantry_spec::lower(&load_versions(
        "nested",
        &[
            ("2024.0", paths("search", "", "a"), none.clone()),
            ("2026.0", paths("ai_sessions", "_v2026.0", "b"), none),
        ],
        None,
    ))
    .unwrap();
    let mut names: Vec<&str> = lowering
        .program
        .decls
        .iter()
        .map(|d| d.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names.len(), 4, "{names:?}");
    assert!(names.contains(&"GetResponse") && names.contains(&"GetAiSessionsResponse"));
}
