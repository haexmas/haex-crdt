//! `ColumnChange.delivered_at`: absent on the wire unless set, and the
//! delivery HLC falls back to the change's own HLC.

use serde_json::json;

use crate::crdt::scanner::ColumnChange;

fn change(delivered_at: Option<&str>) -> ColumnChange {
    ColumnChange {
        table_name: "items".into(),
        row_pks: r#"{"id":"a"}"#.into(),
        column_name: "title".into(),
        hlc_timestamp: "7/aa".into(),
        value: json!("v"),
        device_id: "d".into(),
        sig: None,
        delivered_at: delivered_at.map(str::to_string),
    }
}

#[test]
fn a_change_without_a_delivery_stamp_serializes_as_before() {
    let wire = serde_json::to_value(change(None)).unwrap();
    assert!(wire.get("deliveredAt").is_none());
    let back: ColumnChange = serde_json::from_value(wire).unwrap();
    assert_eq!(back.delivered_at, None);
    assert_eq!(back.delivery_hlc(), "7/aa");
}

#[test]
fn a_delivery_stamp_round_trips_and_is_the_delivery_hlc() {
    let wire = serde_json::to_value(change(Some("9/bb"))).unwrap();
    assert_eq!(wire["deliveredAt"], json!("9/bb"));
    let back: ColumnChange = serde_json::from_value(wire).unwrap();
    assert_eq!(back.delivery_hlc(), "9/bb");
    assert_eq!(back.hlc_timestamp, "7/aa");
}
