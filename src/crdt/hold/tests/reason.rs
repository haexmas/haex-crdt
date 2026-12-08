use crate::crdt::apply::ConstraintKind;
use crate::crdt::hold::HeldReason;

#[test]
fn every_reason_reads_back_as_it_was_stored() {
    let reasons = [
        HeldReason::MissingTable("items".into()),
        HeldReason::MissingColumn {
            table: "items".into(),
            column: "title.with.dots".into(),
        },
        HeldReason::IncompleteRow {
            table: "items".into(),
        },
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::NotNull,
        },
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::Unique,
        },
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::PrimaryKey,
        },
        HeldReason::Constraint {
            table: "items".into(),
            kind: ConstraintKind::Check,
        },
        HeldReason::AfterHeld,
        HeldReason::Policy("purging".into()),
        HeldReason::Refetch,
        HeldReason::UnknownSigner,
        HeldReason::AwaitingNewerWrite {
            table: "items".into(),
        },
    ];
    for reason in reasons {
        let (name, detail) = reason.to_columns();
        assert_eq!(
            HeldReason::from_columns(name, detail.as_deref()),
            Some(reason.clone()),
            "{name}"
        );
    }
}

#[test]
fn an_unknown_reason_reads_back_as_none() {
    assert_eq!(HeldReason::from_columns("later", Some("items")), None);
    assert_eq!(HeldReason::from_columns("missing_table", None), None);
}
