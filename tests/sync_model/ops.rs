//! The local writes the model generates, over a few shared keys and values
//! so replicas keep writing the same cells.

use haex_crdt::rusqlite::types::Value;
use proptest::prelude::*;

pub const IDS: [&str; 3] = ["r0", "r1", "r2"];
pub const TITLES: [&str; 3] = ["a", "b", "c"];
pub const TAG_IDS: [&str; 2] = ["t0", "t1"];
const LABELS: [&str; 2] = ["x", "y"];
const SLUGS: [&str; 2] = ["p", "q"];
/// BLOB parts of the attachments' key.
pub const HASHES: [&[u8]; 2] = [&[0x01], &[0xab, 0xcd]];
/// Attachment bodies, the empty one included.
pub const BODIES: [&[u8]; 3] = [&[], &[0x00], &[0xff, 0x00, 0x10]];

#[derive(Debug, Clone)]
pub enum Op {
    /// `INSERT … ON CONFLICT DO NOTHING`: creates the row only if it is absent.
    Insert {
        id: usize,
        title: Option<usize>,
        n: Option<i64>,
    },
    /// `INSERT … ON CONFLICT DO UPDATE SET title`: an upsert of one column.
    Upsert {
        id: usize,
        title: Option<usize>,
    },
    SetTitle {
        id: usize,
        title: Option<usize>,
    },
    SetN {
        id: usize,
        n: Option<i64>,
    },
    /// Claims `slug` for the note unless another note here holds it, as an
    /// application checks a unique name before it saves.
    SetSlug {
        id: usize,
        slug: Option<usize>,
    },
    Delete {
        id: usize,
    },
    /// Tags note `note` if the note exists here (the foreign key holds
    /// locally) and the tag does not.
    Tag {
        id: usize,
        note: usize,
        label: usize,
    },
    Relabel {
        id: usize,
        label: usize,
    },
    Untag {
        id: usize,
    },
    /// Adds the attachment `(owner, hash)` unless it exists.
    Attach {
        owner: usize,
        hash: usize,
        body: Option<usize>,
    },
    SetBody {
        owner: usize,
        hash: usize,
        body: Option<usize>,
    },
    Detach {
        owner: usize,
        hash: usize,
    },
}

fn text(values: &[&str], index: usize) -> Value {
    Value::Text(values[index].to_string())
}

fn optional_text(values: &[&str], index: Option<usize>) -> Value {
    index.map_or(Value::Null, |index| text(values, index))
}

fn integer(n: Option<i64>) -> Value {
    n.map_or(Value::Null, Value::Integer)
}

fn blob(values: &[&[u8]], index: usize) -> Value {
    Value::Blob(values[index].to_vec())
}

fn body(index: Option<usize>) -> Value {
    index.map_or(Value::Null, |index| blob(&BODIES, index))
}

impl Op {
    pub fn sql(&self) -> (&'static str, Vec<Value>) {
        let note = |id: usize| text(&IDS, id);
        let tag = |id: usize| text(&TAG_IDS, id);
        let attachment = |owner: usize, hash: usize| vec![note(owner), blob(&HASHES, hash)];
        let with = |mut key: Vec<Value>, value: Value| {
            key.push(value);
            key
        };
        match *self {
            Op::Insert { id, title, n } => (
                "INSERT INTO notes (id, title, n) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO NOTHING",
                vec![note(id), optional_text(&TITLES, title), integer(n)],
            ),
            Op::Upsert { id, title } => (
                "INSERT INTO notes (id, title) VALUES (?1, ?2) \
                 ON CONFLICT(id) DO UPDATE SET title = excluded.title",
                vec![note(id), optional_text(&TITLES, title)],
            ),
            Op::SetTitle { id, title } => (
                "UPDATE notes SET title = ?2 WHERE id = ?1",
                vec![note(id), optional_text(&TITLES, title)],
            ),
            Op::SetN { id, n } => (
                "UPDATE notes SET n = ?2 WHERE id = ?1",
                vec![note(id), integer(n)],
            ),
            Op::SetSlug { id, slug } => (
                "UPDATE notes SET slug = ?2 WHERE id = ?1 \
                 AND NOT EXISTS (SELECT 1 FROM notes WHERE slug = ?2 AND id <> ?1)",
                vec![note(id), optional_text(&SLUGS, slug)],
            ),
            Op::Delete { id } => ("DELETE FROM notes WHERE id = ?1", vec![note(id)]),
            Op::Tag { id, note: on, label } => (
                "INSERT INTO tags (id, note_id, label) SELECT ?1, ?2, ?3 \
                 WHERE EXISTS (SELECT 1 FROM notes WHERE id = ?2) ON CONFLICT(id) DO NOTHING",
                vec![tag(id), note(on), text(&LABELS, label)],
            ),
            Op::Relabel { id, label } => (
                "UPDATE tags SET label = ?2 WHERE id = ?1",
                vec![tag(id), text(&LABELS, label)],
            ),
            Op::Untag { id } => ("DELETE FROM tags WHERE id = ?1", vec![tag(id)]),
            Op::Attach {
                owner,
                hash,
                body: b,
            } => (
                "INSERT INTO attachments (owner, hash, body, size) VALUES (?1, ?2, ?3, length(?3)) \
                 ON CONFLICT(owner, hash) DO NOTHING",
                with(attachment(owner, hash), body(b)),
            ),
            Op::SetBody {
                owner,
                hash,
                body: b,
            } => (
                "UPDATE attachments SET body = ?3, size = length(?3) WHERE owner = ?1 AND hash = ?2",
                with(attachment(owner, hash), body(b)),
            ),
            Op::Detach { owner, hash } => (
                "DELETE FROM attachments WHERE owner = ?1 AND hash = ?2",
                attachment(owner, hash),
            ),
        }
    }
}

pub fn op() -> impl Strategy<Value = Op> {
    let id = 0..IDS.len();
    let title = proptest::option::of(0..TITLES.len());
    let n = proptest::option::of(0i64..3);
    let slug = proptest::option::of(0..SLUGS.len());
    let tag = 0..TAG_IDS.len();
    let label = 0..LABELS.len();
    let hash = 0..HASHES.len();
    let body = proptest::option::of(0..BODIES.len());
    prop_oneof![
        3 => (id.clone(), title.clone(), n.clone()).prop_map(|(id, title, n)| Op::Insert { id, title, n }),
        1 => (id.clone(), title.clone()).prop_map(|(id, title)| Op::Upsert { id, title }),
        3 => (id.clone(), title).prop_map(|(id, title)| Op::SetTitle { id, title }),
        2 => (id.clone(), n).prop_map(|(id, n)| Op::SetN { id, n }),
        2 => (id.clone(), slug).prop_map(|(id, slug)| Op::SetSlug { id, slug }),
        2 => id.clone().prop_map(|id| Op::Delete { id }),
        2 => (tag.clone(), id.clone(), label.clone()).prop_map(|(id, note, label)| Op::Tag { id, note, label }),
        2 => (tag.clone(), label).prop_map(|(id, label)| Op::Relabel { id, label }),
        1 => tag.prop_map(|id| Op::Untag { id }),
        2 => (id.clone(), hash.clone(), body.clone()).prop_map(|(owner, hash, body)| Op::Attach { owner, hash, body }),
        2 => (id.clone(), hash.clone(), body).prop_map(|(owner, hash, body)| Op::SetBody { owner, hash, body }),
        1 => (id, hash).prop_map(|(owner, hash)| Op::Detach { owner, hash }),
    ]
}
