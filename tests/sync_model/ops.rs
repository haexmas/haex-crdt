//! The local writes the model generates, over a few shared keys and values
//! so replicas keep writing the same cells.

use haex_crdt::rusqlite::types::Value;
use proptest::prelude::*;

pub const IDS: [&str; 3] = ["r0", "r1", "r2"];
pub const TITLES: [&str; 3] = ["a", "b", "c"];
pub const TAG_IDS: [&str; 2] = ["t0", "t1"];
const LABELS: [&str; 2] = ["x", "y"];
const SLUGS: [&str; 2] = ["p", "q"];
/// The attachments' BLOB keys.
pub const HASHES: [&[u8]; 2] = [&[0x01], &[0xab, 0xcd]];
/// Attachment bodies, the empty one included.
pub const BODIES: [&[u8]; 3] = [&[], &[0x00], &[0xff, 0x00, 0x10]];
/// Few emails, so contacts made apart often share one and merge.
const EMAILS: [&str; 2] = ["e0", "e1"];
const NAMES: [&str; 2] = ["m", "o"];
/// The contacts the other contact operations name: the first ones made.
const CONTACTS: usize = 4;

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
    /// Adds the attachment `hash` for `owner` unless `hash` exists.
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
    /// Joins note `note` and tag `tag` if both exist here (the foreign keys
    /// hold locally) and the pair is not joined yet.
    Join {
        note: usize,
        tag: usize,
        label: Option<usize>,
    },
    SetJoinLabel {
        note: usize,
        tag: usize,
        label: Option<usize>,
    },
    Unjoin {
        note: usize,
        tag: usize,
    },
    /// Adds contact `id` unless a contact here has `email` or `id`, as an
    /// application looks a contact up before it adds one. Every contact
    /// gets a new `id` ([`number_contacts`]): a random id is never reused.
    AddContact {
        id: usize,
        email: usize,
        name: Option<usize>,
    },
    /// Adds contact `id` again, one of the first ones made, under the same
    /// condition as [`Op::AddContact`]: after a merge, the merged key comes
    /// back as a new row.
    RecreateContact {
        id: usize,
        email: usize,
        name: Option<usize>,
    },
    SetContactName {
        id: usize,
        name: Option<usize>,
    },
    /// Points note `note` at contact `contact` if the contact exists here.
    Link {
        note: usize,
        contact: usize,
    },
}

fn text(values: &[&str], index: usize) -> Value {
    Value::Text(values[index].to_string())
}

fn optional_text(values: &[&str], index: Option<usize>) -> Value {
    index.map_or(Value::Null, |index| text(values, index))
}

fn contact(id: usize) -> Value {
    Value::Text(format!("c{id}"))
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
        let join = |on: usize, by: usize| vec![note(on), tag(by)];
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
                 ON CONFLICT(hash) DO NOTHING",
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
            Op::Join {
                note: on,
                tag: by,
                label,
            } => (
                "INSERT INTO note_tags (note_id, tag_id, label) SELECT ?1, ?2, ?3 \
                 WHERE EXISTS (SELECT 1 FROM notes WHERE id = ?1) \
                 AND EXISTS (SELECT 1 FROM tags WHERE id = ?2) \
                 ON CONFLICT(note_id, tag_id) DO NOTHING",
                with(join(on, by), optional_text(&LABELS, label)),
            ),
            Op::SetJoinLabel {
                note: on,
                tag: by,
                label,
            } => (
                "UPDATE note_tags SET label = ?3 WHERE note_id = ?1 AND tag_id = ?2",
                with(join(on, by), optional_text(&LABELS, label)),
            ),
            Op::Unjoin { note: on, tag: by } => (
                "DELETE FROM note_tags WHERE note_id = ?1 AND tag_id = ?2",
                join(on, by),
            ),
            Op::AddContact { id, email, name } | Op::RecreateContact { id, email, name } => (
                "INSERT INTO contacts (id, email, name) SELECT ?1, ?2, ?3 \
                 WHERE NOT EXISTS (SELECT 1 FROM contacts WHERE email = ?2 OR id = ?1)",
                vec![contact(id), text(&EMAILS, email), optional_text(&NAMES, name)],
            ),
            Op::SetContactName { id, name } => (
                "UPDATE contacts SET name = ?2 WHERE id = ?1",
                vec![contact(id), optional_text(&NAMES, name)],
            ),
            Op::Link { note: on, contact: to } => (
                "UPDATE notes SET contact_id = ?2 WHERE id = ?1 \
                 AND EXISTS (SELECT 1 FROM contacts WHERE id = ?2)",
                vec![note(on), contact(to)],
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
    let join_label = proptest::option::of(0..LABELS.len());
    let name = proptest::option::of(0..NAMES.len());
    prop_oneof![
        3 => (id.clone(), title.clone(), n.clone()).prop_map(|(id, title, n)| Op::Insert { id, title, n }),
        1 => (id.clone(), title.clone()).prop_map(|(id, title)| Op::Upsert { id, title }),
        3 => (id.clone(), title).prop_map(|(id, title)| Op::SetTitle { id, title }),
        2 => (id.clone(), n).prop_map(|(id, n)| Op::SetN { id, n }),
        2 => (id.clone(), slug).prop_map(|(id, slug)| Op::SetSlug { id, slug }),
        2 => id.clone().prop_map(|id| Op::Delete { id }),
        2 => (tag.clone(), id.clone(), label.clone()).prop_map(|(id, note, label)| Op::Tag { id, note, label }),
        2 => (tag.clone(), label).prop_map(|(id, label)| Op::Relabel { id, label }),
        1 => tag.clone().prop_map(|id| Op::Untag { id }),
        2 => (id.clone(), hash.clone(), body.clone()).prop_map(|(owner, hash, body)| Op::Attach { owner, hash, body }),
        2 => (id.clone(), hash.clone(), body).prop_map(|(owner, hash, body)| Op::SetBody { owner, hash, body }),
        1 => (id.clone(), hash).prop_map(|(owner, hash)| Op::Detach { owner, hash }),
        2 => (id.clone(), tag.clone(), join_label.clone()).prop_map(|(note, tag, label)| Op::Join { note, tag, label }),
        2 => (id.clone(), tag.clone(), join_label).prop_map(|(note, tag, label)| Op::SetJoinLabel { note, tag, label }),
        1 => (id.clone(), tag).prop_map(|(note, tag)| Op::Unjoin { note, tag }),
        2 => (0..EMAILS.len(), name.clone()).prop_map(|(email, name)| Op::AddContact { id: 0, email, name }),
        1 => (0..CONTACTS, 0..EMAILS.len(), name.clone()).prop_map(|(id, email, name)| Op::RecreateContact { id, email, name }),
        1 => (0..CONTACTS, name).prop_map(|(id, name)| Op::SetContactName { id, name }),
        2 => (id, 0..CONTACTS).prop_map(|(note, contact)| Op::Link { note, contact }),
    ]
}

/// Gives every [`Op::AddContact`] of `ops`, in order, the next contact id
/// from `next`.
pub fn number_contacts<'a>(ops: impl IntoIterator<Item = &'a mut Op>, next: &mut usize) {
    for op in ops {
        if let Op::AddContact { id, .. } = op {
            *id = *next;
            *next += 1;
        }
    }
}
