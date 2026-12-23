use super::*;

/// PROP v3 with one object `Obj` (class `Cls`) holding `mValue: u32 = 5`.
fn one_object_bin() -> Vec<u8> {
    let obj = BinObject {
        path_hash: fnv1a_32("Obj"),
        class_hash: fnv1a_32("Cls"),
        fields: vec![BinField {
            name: fnv1a_32("mValue"),
            value: BinValue::Fixed(KIND_U32, 5u32.to_le_bytes().to_vec()),
        }],
    };
    let pb = PropBin {
        version: 3,
        classes: vec![obj.class_hash],
        objects: vec![encode_object(&obj).unwrap()],
        ..Default::default()
    };
    pb.to_bytes()
}

fn edits(yaml: &str) -> Vec<YVal> {
    serde_yaml::from_str::<YVal>(yaml).unwrap().as_sequence().unwrap().clone()
}

/// Edits of a BIN that stands alone.
fn apply(bin: &[u8], edits: &[YVal]) -> Result<(Vec<u8>, GameDataReport)> {
    apply_module_edits_with_refs(bin, edits, &ClassSchema::new(), None)
}

#[test]
fn complete_edit_has_no_details() {
    let (out, rep) = apply(&one_object_bin(), &edits("- Obj:\n    mValue: 9\n")).unwrap();
    assert!(rep.is_complete(), "{:?}", rep.skipped_details);
    assert_eq!(rep.properties, 1);
    let pb = PropBin::parse(&out).unwrap();
    let o = decode_object(pb.classes[0], &pb.objects[0]).unwrap();
    assert_eq!(o.fields[0].value, BinValue::Fixed(KIND_U32, 9u32.to_le_bytes().to_vec()));
    assert!(rep.ensure_complete("t").is_ok());
}

#[test]
fn failures_are_listed_not_counted_silently() {
    let e = edits(
        "- Obj:\n    mValue: not-a-number\n- Missing:\n    mValue: 1\n- objects:\n    New:\n      class: NoSuchClass\n- overrides:\n    a: b\n- -links: data/not/linked.bin\n",
    );
    let (_, rep) = apply(&one_object_bin(), &e).unwrap();
    let all = rep.skipped_details.join("\n");
    assert_eq!(rep.skipped_details.len(), 5);
    assert!(all.contains("entry 'Obj' field 'mValue'"), "{all}");
    assert!(all.contains("entry 'Missing'"), "{all}");
    assert!(all.contains("unknown class 'NoSuchClass'"), "{all}");
    assert!(all.contains("unsupported game_data feature: overrides"), "{all}");
    assert!(all.contains("-links: 'data/not/linked.bin'"), "{all}");
    let err = rep.ensure_complete("data/x.bin").unwrap_err().to_string();
    assert!(err.contains("5 edit(s) for data/x.bin"), "{err}");
}

#[test]
fn known_class_object_is_created() {
    let e = edits("- objects:\n    New:\n      class: Cls\n      set:\n        mValue: 3\n");
    let (out, rep) = apply(&one_object_bin(), &e).unwrap();
    assert!(rep.is_complete(), "{:?}", rep.skipped_details);
    assert_eq!(PropBin::parse(&out).unwrap().objects.len(), 2);
}

#[test]
fn strict_yaml_parsing() {
    let ok =
        parse_game_data_yaml("version: 1\nmodules:\n- target: data/a.bin\n  edits:\n  - Obj: {mValue: 1}\n").unwrap();
    assert_eq!(ok.len(), 1);
    assert_eq!(ok[0].target_hash, xxh64(b"data/a.bin", 0));
    let compact = parse_game_data_yaml("modules:\n- target: 00000000000000ff\n  Obj: {mValue: 1}\n").unwrap();
    assert_eq!(compact[0].target_hash, 0xff);
    for bad in [
        "version: 2\nmodules: []\n",
        "modules:\n- edits: []\n",
        "modules:\n- 3\n",
        "modules: {}\n",
        "modules: []\noverrides: {}\n",
        "modules:\n- target: a.bin\n  edits: {}\n",
        "modules:\n- target: a.bin\n  edits: []\n  overrides: {}\n",
    ] {
        assert!(parse_game_data_yaml(bad).is_err(), "should fail: {bad}");
    }
}

#[test]
fn ptch_bin_edits_update_existing_and_append_new_patches() {
    let target_h = fnv1a_32("Ui/Panel");
    let base_obj = BinObject {
        path_hash: target_h,
        class_hash: fnv1a_32("UiElement"),
        fields: vec![
            BinField { name: fnv1a_32("Enabled"), value: BinValue::Fixed(KIND_BOOL, vec![1]) },
            BinField { name: fnv1a_32("FlipX"), value: BinValue::Fixed(KIND_BOOL, vec![0]) },
        ],
    };
    let mut schema = ClassSchema::new();
    let base_bin = PropBin {
        version: 3,
        classes: vec![base_obj.class_hash],
        objects: vec![encode_object(&base_obj).unwrap()],
        ..Default::default()
    }
    .to_bytes();
    schema.harvest_bin(&base_bin);
    let mut refs = HashMap::new();
    refs.insert(target_h, base_obj);

    let ptch_bytes = PropBin {
        version: 3,
        ptch_header: Some([1, 0, 0, 0, 0, 0, 0, 0]),
        patches: vec![BinPatch::encode(target_h, b"Enabled", &BinValue::Fixed(KIND_BOOL, vec![1])).unwrap()],
        ..Default::default()
    }
    .to_bytes();

    let e = edits(&format!("- '0x{target_h:08x}':\n    Enabled: false\n    FlipX: true\n"));
    let (out, rep) = apply_module_edits_with_refs(&ptch_bytes, &e, &schema, Some(&refs)).unwrap();
    assert!(rep.is_complete(), "{:?}", rep.skipped_details);
    assert_eq!(rep.properties, 2);
    let pb = PropBin::parse(&out).unwrap();
    assert!(pb.is_ptch());
    assert_eq!(pb.patches.len(), 2);
    let (p0, v0) = pb.patches[0].decode().unwrap();
    let (p1, v1) = pb.patches[1].decode().unwrap();
    assert_eq!(p0, b"Enabled");
    assert_eq!(v0, BinValue::Fixed(KIND_BOOL, vec![0]));
    assert_eq!(p1, b"FlipX");
    assert_eq!(v1, BinValue::Fixed(KIND_BOOL, vec![1]));
}

#[test]
fn schema_field_fallback_and_rgba_option_inference() {
    // Sibling class defines `HorizontalJustification: u8` and `outlineColor: RGBA`.
    let sibling = BinObject {
        path_hash: fnv1a_32("Sib"),
        class_hash: fnv1a_32("LayoutHorizontal"),
        fields: vec![
            BinField { name: fnv1a_32("HorizontalJustification"), value: BinValue::Fixed(KIND_U8, vec![2]) },
            BinField { name: fnv1a_32("outlineColor"), value: BinValue::Fixed(KIND_RGBA, vec![1, 2, 3, 255]) },
        ],
    };
    let target = BinObject { path_hash: fnv1a_32("Target"), class_hash: fnv1a_32("LayoutVertical"), fields: vec![] };
    let mut schema = ClassSchema::new();
    let sib_bin = PropBin {
        version: 3,
        classes: vec![sibling.class_hash],
        objects: vec![encode_object(&sibling).unwrap()],
        ..Default::default()
    }
    .to_bytes();
    schema.harvest_bin(&sib_bin);
    let tgt_bin = PropBin {
        version: 3,
        classes: vec![target.class_hash],
        objects: vec![encode_object(&target).unwrap()],
        ..Default::default()
    }
    .to_bytes();
    let e = edits(
        "- Target:\n    HorizontalJustification: 0\n    outlineColor:\n      - [0, 0, 0, 0]\n    LevelTextColorSelf: [40, 214, 247, 255]\n",
    );
    let (out, rep) = apply_module_edits_with_refs(&tgt_bin, &e, &schema, None).unwrap();
    assert!(rep.is_complete(), "{:?}", rep.skipped_details);
    let pb = PropBin::parse(&out).unwrap();
    let o = decode_object(pb.classes[0], &pb.objects[0]).unwrap();
    assert_eq!(o.fields.len(), 3);
    assert_eq!(o.fields[0].value, BinValue::Fixed(KIND_U8, vec![0]));
    assert_eq!(
        o.fields[1].value,
        BinValue::Option(KIND_RGBA, Some(Box::new(BinValue::Fixed(KIND_RGBA, vec![0, 0, 0, 0]))))
    );
    assert_eq!(o.fields[2].value, BinValue::Fixed(KIND_RGBA, vec![40, 214, 247, 255]));
}

/// `links` names the dependencies of the BIN only at the top of an edit: inside a structure it is a
/// property, and one that does not exist is reported.
#[test]
fn links_inside_a_structure_is_a_property() {
    let inner = BinStruct {
        class_hash: fnv1a_32("Inner"),
        fields: vec![BinField { name: fnv1a_32("links"), value: BinValue::String(b"old".to_vec()) }],
    };
    let obj = BinObject {
        path_hash: fnv1a_32("Obj"),
        class_hash: fnv1a_32("Cls"),
        fields: vec![BinField { name: fnv1a_32("inner"), value: BinValue::Struct(KIND_EMBED, Some(inner)) }],
    };
    let bin = PropBin {
        version: 3,
        classes: vec![obj.class_hash],
        objects: vec![encode_object(&obj).unwrap()],
        ..Default::default()
    }
    .to_bytes();
    let (out, rep) = apply(&bin, &edits("- Obj:\n    inner:\n      links: new\n")).unwrap();
    assert!(rep.is_complete() && rep.properties == 1 && rep.links == 0, "{:?}", rep.skipped_details);
    let pb = PropBin::parse(&out).unwrap();
    assert!(pb.dependencies.is_empty());
    let after = decode_object(pb.classes[0], &pb.objects[0]).unwrap();
    let BinValue::Struct(_, Some(inner)) = &after.fields[0].value else { panic!("{after:?}") };
    assert_eq!(inner.fields[0].value, BinValue::String(b"new".to_vec()));
    let (_, rep) = apply(&bin, &edits("- Obj:\n    inner:\n      +links: new\n")).unwrap();
    assert_eq!(rep.skipped_details.len(), 1, "a text takes no items");
}

/// A document with the edits `edits` (a YAML list) of `target`.
fn document(target: &str, edits: &str) -> String {
    format!("version: 1\nmodules:\n- target: {target}\n  edits: [{edits}]\n")
}

/// Edits of two mods go together unless they change the same thing in different ways, however each of them
/// writes the way to it.
#[test]
fn documents_are_joined_unless_they_change_the_same_thing() {
    let obj = format!("0x{:08x}", fnv1a_32("Obj"));
    let same_object = format!("{{'{obj}': {{mvalue: 2}}}}");
    for (a, b, together) in [
        ("{Obj: {mValue: 1}}", "{Obj: {mOther: 2}}", true),
        ("{Obj: {mValue: 1}}", "{Other: {mValue: 2}}", true),
        ("{Obj: {mValue: 1}}", "{Obj: {mValue: 1}}", true),
        ("{Obj: {mValue: 1}}", "{Obj: {mValue: 2}}", false),
        ("{Obj: {mValue: 1}}", same_object.as_str(), false),
        // Inside of one structure.
        ("{Obj: {inner: {a: 1}}}", "{Obj: {inner.b: 2}}", true),
        ("{Obj: {inner: {a: 1}}}", "{Obj: {inner.a: 2}}", false),
        ("{Obj: {inner: null}}", "{Obj: {inner.a: 2}}", false),
        ("{Obj: {'list[0]': 1}}", "{Obj: {'list[1]': 1}}", true),
        ("{Obj: {list: [1, 2]}}", "{Obj: {'list[0]': 1}}", false),
        // Added to one list or map.
        ("{Obj: {+list: [1]}}", "{Obj: {+list: [2]}}", true),
        ("{Obj: {+list: [1, 3]}}", "{Obj: {+list: [3]}}", false),
        ("{Obj: {+list: [1]}}", "{Obj: {-list: [1]}}", false),
        ("{Obj: {+list: [1]}}", "{Obj: {list: [2]}}", false),
        ("{Obj: {+list: [1]}}", "{Obj: {'list[0]': 5}}", true),
        ("{Obj: {+map: {x: 1}}}", "{Obj: {+map: {y: 1}}}", true),
        ("{Obj: {+map: {x: 1}}}", "{Obj: {+map: {x: 2}}}", false),
        // Whole objects.
        ("{objects: {New: {class: Cls}}}", "{objects: {Other: {class: Cls}}}", true),
        ("{objects: {New: {class: Cls}}}", "{objects: {New: {class: Cls, set: {mValue: 1}}}}", false),
        ("{objects: {Obj: {remove: true}}}", "{Obj: {mValue: 1}}", false),
        // Dependencies.
        ("{links: data/x.bin}", "{+links: [data/x.bin, data/y.bin]}", true),
        ("{links: data/x.bin}", "{-links: DATA/x.bin}", false),
    ] {
        for (first, second) in [(a, b), (b, a)] {
            let joined = join_game_data(&[document("data/a.bin", first), document("data/a.bin", second)]);
            assert_eq!(joined.is_ok(), together, "{first} and {second}: {joined:?}");
            // In different files nothing meets.
            join_game_data(&[document("data/a.bin", first), document("data/b.bin", second)]).unwrap();
        }
    }
    // One document may set a value twice, as it always could.
    let twice = document("data/a.bin", "{Obj: {mValue: 1}}, {Obj: {mValue: 2}}");
    join_game_data(&[twice, document("data/a.bin", "{Obj: {mOther: 1}}")]).unwrap();
}

/// The joined document does what the documents do, one after the other.
#[test]
fn a_joined_document_does_what_each_does() {
    let documents = [
        document("data/a.bin", "{Obj: {mValue: 9}}, {links: data/x.bin}"),
        document("data/a.bin", "{objects: {New: {class: Cls, set: {mValue: 3}}}}"),
        "modules:\n- target: data/a.bin\n  '+links': data/y.bin\n".to_string(),
    ];
    let edit_all = |documents: &[String]| {
        let modules = documents.iter().flat_map(|d| parse_game_data_yaml(d).unwrap());
        modules.fold(one_object_bin(), |bin, m| {
            let (out, rep) = apply(&bin, &m.edits).unwrap();
            assert!(rep.is_complete(), "{:?}", rep.skipped_details);
            out
        })
    };
    let one_by_one = edit_all(&documents);
    assert_ne!(one_by_one, one_object_bin());
    assert!(edit_all(&[join_game_data(&documents).unwrap()]) == one_by_one);
}
