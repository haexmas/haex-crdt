//! A merge's write a constraint refused, where no rule of [`super::land`]
//! applies: the policy decides about the row whose write or delete set the
//! merge off, and the round is rolled back.

use std::collections::HashMap;

use rusqlite::Transaction;

use super::Merges;
use crate::crdt::apply::attempt::RowHold;
use crate::crdt::apply::delete_propagation::canonical_row_key;
use crate::crdt::apply::policy::ApplyPolicy;
use crate::crdt::apply::policy_types::{ConstraintDecision, RowWrite, WrittenColumn};
use crate::crdt::apply::report::{
    ApplyOutcome, ConstraintViolation, RowWriteKind, SkipReason, SkippedChange,
};
use crate::crdt::apply::write::classify_constraint;
use crate::crdt::hlc::hlc_max;
use crate::crdt::hold::classify::Candidate;
use crate::crdt::scanner::ColumnChange;
use crate::crdt::trigger::get_table_schema;
use crate::db::core::ValueConverter;
use crate::db::error::DatabaseError;
use crate::error::{Error, Result};

/// Rows left out of the rounds, by canonical row key.
pub(crate) type SkippedRows = HashMap<(String, String), ConstraintViolation>;

/// The received row a merge was set off by.
#[derive(Clone, Default)]
pub(crate) struct Origin {
    pub table_name: String,
    pub row_pks: String,
    pub exists: bool,
}

pub(crate) struct Refusal {
    pub origin: Origin,
    pub violation: ConstraintViolation,
    error: rusqlite::Error,
}

impl Merges {
    /// Names the row the next merge writes are made for.
    pub(crate) fn set_origin(&mut self, table_name: &str, row_pks: &str, exists: bool) {
        self.origin = Origin {
            table_name: table_name.to_string(),
            row_pks: row_pks.to_string(),
            exists,
        };
    }

    /// Records a constraint failure of `result`, `None` then; any other
    /// result passes.
    pub(crate) fn guard<T>(&mut self, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(Error::Sqlite(error)) => {
                let Some(kind) = classify_constraint(&error) else {
                    return Err(Error::Sqlite(error));
                };
                let write = if self.origin.exists {
                    RowWriteKind::Update
                } else {
                    RowWriteKind::Insert
                };
                self.refused = Some(Refusal {
                    origin: self.origin.clone(),
                    violation: ConstraintViolation { write, kind },
                    error,
                });
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn is_refused(&self) -> bool {
        self.refused.is_some()
    }

    pub(crate) fn take_refusal(&mut self) -> Option<Refusal> {
        self.refused.take()
    }
}

impl Refusal {
    /// Applies the policy's decision about the origin row, whose changes
    /// are among `attempted`: a hold goes to `holds`, a skip to `skipped`.
    /// Returns `false` for a skip, after which the round runs again.
    pub(crate) fn decide(
        self,
        tx: &Transaction<'_>,
        policy: &mut dyn ApplyPolicy,
        attempted: &[Candidate],
        holds: &mut Vec<RowHold>,
        skipped: &mut SkippedRows,
    ) -> Result<bool> {
        let Origin {
            table_name,
            row_pks,
            ..
        } = self.origin;
        let key = canonical_row_key(&table_name, &row_pks);
        let sent: Vec<_> = attempted
            .iter()
            .flat_map(Candidate::indexed)
            .filter(|(_, c)| canonical_row_key(&c.table_name, &c.row_pks) == key)
            .collect();
        let decision = ask(
            tx,
            policy,
            (&table_name, &row_pks),
            &sent,
            self.violation,
            &self.error,
        )?;
        match decision {
            ConstraintDecision::Hold => {
                holds.push(RowHold {
                    table_name,
                    row_pks,
                    kind: self.violation.kind,
                    write: self.violation.write,
                });
                Ok(true)
            }
            ConstraintDecision::SkipRow => {
                // Skipping a row twice would repeat the round for ever.
                if key.is_none_or(|key| skipped.insert(key, self.violation).is_some()) {
                    return Err(DatabaseError::ValidationError {
                        reason: "skipping a refused merge made no progress".to_string(),
                    }
                    .into());
                }
                Ok(false)
            }
            ConstraintDecision::Abort => Err(Error::Sqlite(self.error)),
        }
    }
}

/// Calls `on_constraint` for row `row_pks` of `table_name` with the values
/// `sent` for it.
fn ask(
    tx: &Transaction<'_>,
    policy: &mut dyn ApplyPolicy,
    (table_name, row_pks): (&str, &str),
    sent: &[(usize, &ColumnChange)],
    violation: ConstraintViolation,
    error: &rusqlite::Error,
) -> Result<ConstraintDecision> {
    let values = sent
        .iter()
        .map(|(_, c)| ValueConverter::convert_params(std::slice::from_ref(&c.value)))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let columns: Vec<WrittenColumn<'_>> = sent
        .iter()
        .zip(values.iter().flatten())
        .map(|((input_index, change), value)| WrittenColumn {
            input_index: *input_index,
            change,
            value,
        })
        .collect();
    let schema = get_table_schema(tx, table_name).map_err(DatabaseError::from)?;
    let parsed =
        serde_json::from_str(row_pks).map_err(|source| DatabaseError::SerializationError {
            context: format!("row key of a merge in '{table_name}'"),
            source,
        })?;
    let attempted = RowWrite {
        table_name,
        row_pks_json: row_pks,
        row_pks: &parsed,
        schema: &schema,
        columns: &columns,
        row_hlc: hlc_max(sent.iter().map(|(_, c)| c.hlc_timestamp.as_str())).unwrap_or_default(),
    };
    policy.on_constraint(tx, attempted, violation, error)
}

/// The changes of `ready` for rows the policy has not skipped, the others
/// recorded as skipped.
pub(crate) fn without_skipped<'a>(
    ready: &'a [Candidate],
    skipped: &SkippedRows,
    outcome: &mut ApplyOutcome,
) -> Vec<(usize, &'a ColumnChange)> {
    let mut kept = Vec::new();
    for (input_index, change) in ready.iter().flat_map(Candidate::indexed) {
        let violation = canonical_row_key(&change.table_name, &change.row_pks)
            .and_then(|key| skipped.get(&key));
        match violation {
            Some(violation) => {
                outcome.report.skipped_constraint += 1;
                outcome.skipped.push(SkippedChange {
                    input_index,
                    reason: SkipReason::Constraint(*violation),
                });
            }
            None => kept.push((input_index, change)),
        }
    }
    kept
}
