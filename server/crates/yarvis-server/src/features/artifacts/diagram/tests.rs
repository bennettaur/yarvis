use serde_json::{Map, Value, json};

use super::*;

fn rect(id: &str, x: i64, y: i64, extra: Value) -> Value {
    let mut v =
        json!({ "id": id, "type": "rectangle", "x": x, "y": y, "width": 100, "height": 50 });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v
}

fn diagram(elements: Value) -> Result<Diagram, DiagramError> {
    check_diagram(Diagram {
        elements: parse_elements(elements.as_array().unwrap())?,
    })
}

fn base() -> Diagram {
    diagram(json!([
        rect("api", 0, 0, json!({ "label": { "text": "API" } })),
        rect("db", 300, 0, json!({})),
        { "id": "api-db", "type": "arrow", "start": { "id": "api" }, "end": { "id": "db" } },
    ]))
    .unwrap()
}

fn find<'a>(d: &'a Diagram, id: &str) -> &'a Map<String, Value> {
    d.elements.iter().find(|e| e.id() == id).unwrap().as_map()
}

fn patches(value: Value) -> Vec<Map<String, Value>> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_object().unwrap().clone())
        .collect()
}

fn upsert(value: Value) -> DiagramChanges {
    DiagramChanges {
        upsert: patches(value),
        remove: Vec::new(),
    }
}

fn remove(ids: &[&str]) -> DiagramChanges {
    DiagramChanges {
        upsert: Vec::new(),
        remove: ids.iter().map(|s| s.to_string()).collect(),
    }
}

fn err(result: Result<impl std::fmt::Debug, DiagramError>) -> String {
    result.unwrap_err().0
}

fn ids(d: &Diagram) -> Vec<&str> {
    d.elements.iter().map(Element::id).collect()
}

mod checking_a_diagram {
    use super::*;

    #[test]
    fn draws_an_arrow_bound_at_both_ends_straight_between_the_shapes_outlines() {
        let d = base();
        let arrow = find(&d, "api-db");
        assert_eq!(arrow["x"], json!(100));
        assert_eq!(arrow["y"], json!(25));
        assert_eq!(arrow["points"], json!([[0, 0], [200, 0]]));
    }

    #[test]
    fn keeps_an_unbound_arrow_where_it_was_drawn() {
        let d = diagram(json!([
            { "id": "free", "type": "line", "x": 5, "y": 6, "points": [[0, 0], [10, 20], [30, 0]] }
        ]))
        .unwrap();
        let line = find(&d, "free");
        assert_eq!(line["x"], json!(5));
        assert_eq!(line["y"], json!(6));
        assert_eq!(line["points"], json!([[0, 0], [10, 20], [30, 0]]));
    }

    #[test]
    fn refuses_duplicate_ids_a_binding_to_something_that_isnt_a_shape_and_an_arrow_with_no_position()
     {
        assert!(
            err(diagram(json!([
                rect("a", 0, 0, json!({})),
                rect("a", 1, 1, json!({}))
            ])))
            .contains("two elements")
        );
        assert!(
            err(diagram(json!([
                { "id": "t", "type": "text", "x": 0, "y": 0, "text": "hi" },
                rect("b", 0, 0, json!({})),
                { "id": "e", "type": "arrow", "start": { "id": "t" }, "end": { "id": "b" } },
            ])))
            .contains("not a rectangle, ellipse or diamond")
        );
        assert!(
            err(diagram(json!([
                rect("b", 0, 0, json!({})),
                { "id": "e", "type": "arrow", "start": { "id": "b" } },
            ])))
            .contains("needs start and end shapes, or x, y and points")
        );
        assert!(
            err(diagram(
                json!([{ "id": "e", "type": "arrow", "x": 0, "y": 0 }])
            ))
            .contains("needs start and end shapes, or x, y and points")
        );
    }

    #[test]
    fn refuses_a_frame_holding_something_missing_a_frame_or_a_child_of_another_frame() {
        let frame = |id: &str, children: &[&str]| json!({ "id": id, "type": "frame", "children": children });
        assert!(err(diagram(json!([frame("f", &["nope"])]))).contains("not an element"));
        assert!(
            err(diagram(json!([frame("f", &[]), frame("g", &["f"])]))).contains("not an element")
        );
        assert!(
            err(diagram(json!([
                rect("a", 0, 0, json!({})),
                frame("f", &["a"]),
                frame("g", &["a"])
            ])))
            .contains("two frames")
        );
    }

    #[test]
    fn caps_the_elements_a_diagram_adds_up_to() {
        let many: Vec<Value> = (0..=MAX_DIAGRAM_ELEMENTS as i64)
            .map(|i| rect(&format!("n{i}"), i, 0, json!({})))
            .collect();
        assert!(err(diagram(Value::Array(many.clone()))).contains("at most"));
        assert_eq!(
            diagram(Value::Array(many[1..].to_vec()))
                .unwrap()
                .elements
                .len(),
            MAX_DIAGRAM_ELEMENTS
        );
    }

    #[test]
    fn reads_empty_content_as_an_empty_diagram() {
        assert_eq!(parse_diagram("").unwrap(), Diagram::default());
    }
}

mod arrows_and_lines {
    use super::*;

    #[test]
    fn aims_a_bound_arrow_at_the_height_a_shape_grows_to_for_its_label() {
        let d = diagram(json!([
            rect("a", 0, 0, json!({ "label": { "text": "a label long enough to wrap onto several lines" } })),
            rect("b", 0, 400, json!({})),
            { "id": "a-b", "type": "arrow", "start": { "id": "a" }, "end": { "id": "b" } },
        ]))
        .unwrap();
        // "a" is drawn taller than its stored 50, so the arrow leaves its grown bottom edge.
        assert!(find(&d, "a-b")["y"].as_f64().unwrap() > 50.0);
    }

    #[test]
    fn refuses_an_arrow_bound_to_the_same_shape_at_both_ends() {
        assert!(
            err(diagram(json!([
                rect("a", 0, 0, json!({})),
                { "id": "loop", "type": "arrow", "start": { "id": "a" }, "end": { "id": "a" } },
            ])))
            .contains("same shape")
        );
    }

    #[test]
    fn keeps_a_line_to_a_path_no_bindings_label_or_arrowheads() {
        let line = parse_elements(&[json!({
            "id": "l", "type": "line", "x": 0, "y": 0, "points": [[0, 0], [10, 0]],
            "start": { "id": "a" }, "label": { "text": "x" }, "endArrowhead": "arrow",
        })])
        .unwrap();
        assert_eq!(
            Value::Object(line[0].as_map().clone()),
            json!({ "id": "l", "type": "line", "x": 0, "y": 0, "points": [[0, 0], [10, 0]] })
        );
        assert!(
            err(parse_elements(&[
                json!({ "id": "l", "type": "line", "x": 0, "y": 0 })
            ]))
            .contains("points")
        );
    }

    #[test]
    fn rejects_a_point_that_isnt_exactly_two_coordinates() {
        let line =
            |points: Value| json!({ "id": "l", "type": "line", "x": 0, "y": 0, "points": points });
        assert!(parse_elements(&[line(json!([[0, 0, 0], [1, 1]]))]).is_err());
        assert!(parse_elements(&[line(json!([[0], [1, 1]]))]).is_err());
    }
}

mod outline_points {
    use super::*;

    #[test]
    fn meets_an_ellipse_and_a_diamond_on_their_outlines_not_their_boxes() {
        let shape = Box {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        // Toward a point up and to the right, so the box corner and outline differ.
        let toward = (200.0, -50.0);
        let (ex, ey) = outline_point(shape, "ellipse", toward);
        assert!((((ex - 100.0) / 100.0).powi(2) + ((ey - 50.0) / 50.0).powi(2) - 1.0).abs() < 0.01);
        let (dx, dy) = outline_point(shape, "diamond", toward);
        assert!(((dx - 100.0).abs() / 100.0 + (dy - 50.0).abs() / 50.0 - 1.0).abs() < 0.01);
    }
}

mod parsing_what_a_tool_call_sent {
    use super::*;

    #[test]
    fn drops_properties_it_doesnt_know_such_as_a_link() {
        let el = parse_elements(&[rect(
            "a",
            0,
            0,
            json!({ "link": "https://evil.example", "seed": 4 }),
        )])
        .unwrap();
        assert!(!el[0].as_map().contains_key("link"));
        assert!(!el[0].as_map().contains_key("seed"));
    }

    #[test]
    fn names_the_element_and_the_property_that_is_wrong() {
        let missing = err(parse_elements(&[
            json!({ "id": "a", "type": "rectangle", "x": 0, "y": 0, "width": 10 }),
        ]));
        assert!(missing.contains("element \"a\": height"), "{missing}");
        assert!(
            err(parse_elements(&[rect(
                "b",
                0,
                0,
                json!({ "backgroundColor": "blue" })
            )]))
            .contains("hex code")
        );
    }

    #[test]
    fn refuses_ids_that_arent_plain() {
        for id in ["a b", "x\"y", "api;", "", &"a".repeat(65)] {
            assert!(
                parse_elements(&[rect(id, 0, 0, json!({}))]).is_err(),
                "{id}"
            );
        }
    }

    #[test]
    fn refuses_oversized_text_far_coordinates_and_huge_sizes() {
        assert!(
            parse_elements(&[rect(
                "a",
                0,
                0,
                json!({ "label": { "text": "x".repeat(501) } })
            )])
            .is_err()
        );
        assert!(parse_elements(&[rect("a", 100_001, 0, json!({}))]).is_err());
        assert!(parse_elements(&[rect("a", 0, 0, json!({ "width": 5_001 }))]).is_err());
    }

    #[test]
    fn caps_how_many_elements_one_change_sends() {
        let ids = |n: usize| (0..n).map(|i| format!("n{i}")).collect::<Vec<_>>();
        let upsert = |n: usize| json!({ "upsert": ids(n).iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() });
        let parse = |v: Value| parse_changes(v.as_object().unwrap());
        assert!(parse(upsert(MAX_DIAGRAM_ELEMENTS)).is_ok());
        assert!(parse(upsert(MAX_DIAGRAM_ELEMENTS + 1)).is_err());
        assert!(parse(json!({ "remove": ids(MAX_DIAGRAM_ELEMENTS + 1) })).is_err());
    }
}

mod diagram_changes {
    use super::*;

    #[test]
    fn merges_an_upsert_into_the_element_with_that_id_and_keeps_its_other_properties() {
        let next = apply_diagram_changes(
            &base(),
            &upsert(json!([{ "id": "db", "backgroundColor": "#a5d8ff" }])),
        )
        .unwrap();
        assert_eq!(
            Value::Object(next.elements[1].as_map().clone()),
            rect("db", 300, 0, json!({ "backgroundColor": "#a5d8ff" }))
        );
    }

    #[test]
    fn clears_a_property_sent_as_null_but_keeps_null_where_it_means_none() {
        let next = apply_diagram_changes(
            &base(),
            &upsert(json!([
                { "id": "api", "label": null, "roundness": null },
                { "id": "api-db", "endArrowhead": null },
            ])),
        )
        .unwrap();
        assert!(!next.elements[0].as_map().contains_key("label"));
        assert_eq!(
            next.elements[0].as_map().get("roundness"),
            Some(&Value::Null)
        );
        assert_eq!(
            next.elements[2].as_map().get("endArrowhead"),
            Some(&Value::Null)
        );
    }

    #[test]
    fn reads_a_null_on_a_new_element_as_unset_as_some_models_send_for_every_unused_property() {
        let el = parse_elements(&[rect(
            "a",
            0,
            0,
            json!({ "label": null, "endArrowhead": null }),
        )])
        .unwrap();
        // `endArrowhead` isn't a rectangle's, so it is dropped like any unknown key.
        assert_eq!(
            Value::Object(el[0].as_map().clone()),
            rect("a", 0, 0, json!({}))
        );
    }

    #[test]
    fn moves_a_bound_arrow_with_the_shape_it_is_bound_to() {
        let next =
            apply_diagram_changes(&base(), &upsert(json!([{ "id": "db", "y": 200 }]))).unwrap();
        assert!(find(&next, "api-db")["points"][1][1].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn adds_a_new_element_which_needs_a_type_and_what_that_type_requires() {
        let next = apply_diagram_changes(
            &base(),
            &upsert(
                json!([{ "id": "note", "type": "text", "x": 0, "y": 100, "text": "Reads only" }]),
            ),
        )
        .unwrap();
        assert_eq!(ids(&next), ["api", "db", "api-db", "note"]);
        assert!(
            err(apply_diagram_changes(
                &base(),
                &upsert(json!([{ "id": "new", "x": 1 }]))
            ))
            .contains("needs a type")
        );
        assert!(
            err(apply_diagram_changes(
                &base(),
                &upsert(json!([{ "id": "new", "type": "rectangle", "x": 1, "y": 1 }]))
            ))
            .contains("element \"new\": width")
        );
    }

    #[test]
    fn wont_change_an_elements_type_in_place() {
        assert!(
            err(apply_diagram_changes(
                &base(),
                &upsert(json!([{ "id": "db", "type": "ellipse" }]))
            ))
            .contains("remove it and add it again")
        );
    }

    #[test]
    fn removes_a_shapes_arrows_with_it_and_drops_both_from_their_frame() {
        let framed = apply_diagram_changes(
            &base(),
            &upsert(json!([{ "id": "f", "type": "frame", "children": ["api", "db", "api-db"] }])),
        )
        .unwrap();
        let without_end = apply_diagram_changes(&framed, &remove(&["db"])).unwrap();
        assert_eq!(ids(&without_end), ["api", "f"]);
        assert_eq!(without_end.elements[1].as_map()["children"], json!(["api"]));
        let without_start = apply_diagram_changes(&framed, &remove(&["api"])).unwrap();
        assert_eq!(ids(&without_start), ["db", "f"]);
        assert_eq!(
            without_start.elements[1].as_map()["children"],
            json!(["db"])
        );
    }

    #[test]
    fn removes_before_it_upserts_so_an_element_can_be_replaced_in_one_call() {
        let changes = DiagramChanges {
            remove: vec!["db".into()],
            upsert: patches(json!([rect("db", 0, 200, json!({ "type": "ellipse" }))])),
        };
        let next = apply_diagram_changes(&base(), &changes).unwrap();
        let db = find(&next, "db");
        assert_eq!(db["type"], "ellipse");
        assert_eq!(db["y"], json!(200));
    }

    #[test]
    fn tells_additions_apart_from_changes_to_what_is_there() {
        let base = base();
        assert!(only_adds(&base, &upsert(json!([{ "id": "new" }]))));
        assert!(!only_adds(&base, &upsert(json!([{ "id": "api", "x": 4 }]))));
        assert!(!only_adds(&base, &remove(&["api-db"])));
        // One new element beside one existing one is still a change to what is there.
        assert!(!only_adds(
            &base,
            &upsert(json!([{ "id": "new" }, { "id": "api", "x": 4 }]))
        ));
        // A new frame around existing elements clips them.
        assert!(!only_adds(
            &base,
            &upsert(json!([{ "id": "f", "type": "frame", "children": ["api"] }]))
        ));
    }
}
