//! The CL-01 canonical form and ohjaa's decision envelope.
//!
//! The canonical form is the one the owner chose at the 2026-12-28 contract
//! review (false-brain `agent-tooling/contracts/envelope.v1.md` §2 and §9,
//! OQ-1…OQ-5), adopted verbatim from sykli (`src/canonical.rs`):
//!
//! - the canonical bytes are **exactly serde_json's compact serialization**
//!   of the code-point-sorted value (OQ-1) — serde_json's map is a BTreeMap,
//!   so keys sort at every depth with no producer-side choice;
//! - **duplicate keys are rejected** at every depth, never last-wins, and
//!   **all floating-point numbers are rejected** (OQ-1), by the `Unique`
//!   visitor below and by a producer-side guard in [`canonical`];
//! - a document that is not valid UTF-8 is not a canonical document;
//! - the identity is **`sha256:<64 lowercase hex>`** over
//!   `domain ‖ 0x00 ‖ canonical bytes`, the domain being the schema ID string
//!   (OQ-2); the `id` field is **excluded from its own hash input**, and
//!   `previous`, `coverage` and attestation sit **inside** the hashed bytes
//!   (OQ-3);
//! - non-UTF-8 payload bytes travel as a JSON array of byte integers 0…255
//!   (OQ-5), never as a lossy string.
//!
//! On top of that form sits `ohjaa-knowledge-decision.v1` (CL-02-O O-1,
//! ratified 2026-12-28): the durable, content-addressed record of a person's
//! decision on a knowledge node, written to `<home>/decisions/<scope>/…` and
//! committed in the same home commit as the node write. The envelope carries
//! **safe identifiers only** (X-6): no absolute paths, no raw text, no
//! machine names — the node's id, kind, status, date and supersedes, the
//! action and the scope. Existing identities never change (X-1): this module
//! touches nothing `applied.toml`'s `fnv1a64:` tripwire holds (O-6).
//!
//! The golden digests of the contract's conformance vectors
//! (`envelope.v1.vectors.json`, group `golden`) are pinned as test vectors
//! below, under their own domain `false-protocol/envelope.v1`, so this
//! implementation is checked against the contract's own bytes.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use knowledge_node::{Node, Scope};

/// The schema ID of ohjaa's decision envelope; also its identity domain
/// (OQ-2: the domain is the schema ID string).
pub const DECISION_SCHEMA: &str = "ohjaa-knowledge-decision.v1";

/// The producer domain of every envelope ohjaa emits.
pub const PRODUCER_DOMAIN: &str = "false-systems/ohjaa";

fn err(e: impl fmt::Display) -> String {
    e.to_string()
}

// serde_json::Value normally keeps the last duplicate key. Reject duplicates
// before deserializing any identity-bearing document, including nested maps,
// and reject every floating-point number: the visitor implements no
// `visit_f64` (mirroring sykli `src/canonical.rs`).
struct Unique(Value);
impl<'de> serde::Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Unique;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON without duplicate keys or floating-point identities")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Unique, M::Error> {
                let mut values = serde_json::Map::new();
                while let Some((key, value)) = map.next_entry::<String, Unique>()? {
                    if values.insert(key.clone(), value.0).is_some() {
                        return Err(serde::de::Error::custom(format!("duplicate key {key:?}")));
                    }
                }
                Ok(Unique(Value::Object(values)))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Unique, S::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<Unique>()? {
                    values.push(value.0);
                }
                Ok(Unique(Value::Array(values)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Unique, E> {
                Ok(Unique(Value::String(v.into())))
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Unique, E> {
                Ok(Unique(Value::Bool(v)))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Unique, E> {
                Ok(Unique(v.into()))
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
        }
        deserializer.deserialize_any(V)
    }
}

/// Decode JSON, rejecting duplicate keys (nested included), floating-point
/// numbers and invalid UTF-8 — never repaired into a different valid-looking
/// document.
pub fn decode(bytes: &[u8]) -> Result<Value, String> {
    let value: Unique = serde_json::from_slice(bytes).map_err(err)?;
    Ok(value.0)
}

/// The producer-side guard of OQ-1: a canonical document carries no
/// floating-point number, at any depth.
fn reject_floats(value: &Value) -> Result<(), String> {
    match value {
        Value::Number(number) if number.is_f64() => {
            Err("a floating-point number in a canonical document".to_owned())
        }
        Value::Array(values) => {
            for value in values {
                reject_floats(value)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for value in map.values() {
                reject_floats(value)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Canonical bytes: sorted object keys at every depth, no insignificant
/// whitespace — exactly serde_json's compact serialization of the value
/// (OQ-1). Floating-point numbers are rejected (OQ-1).
pub fn canonical(value: &Value) -> Result<Vec<u8>, String> {
    reject_floats(value)?;
    serde_json::to_vec(value).map_err(err)
}

/// The value without its `id` field: the hash input (OQ-3 — a hash over bytes
/// containing itself would be circular).
pub fn without_id(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut map = map.clone();
            map.remove("id");
            Value::Object(map)
        }
        other => other.clone(),
    }
}

/// Whether `text` is an envelope id: `sha256:` and 64 lowercase hex digits.
pub fn valid_id(text: &str) -> bool {
    let Some(hex) = text.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The bare SHA-256 of `bytes` as `sha256:<64 lowercase hex>`, for content
/// identities that are not envelope ids (an input snapshot's file hashes).
pub fn content_digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// The domain-separated identity (OQ-2+OQ-3): `sha256:<64 lowercase hex>`
/// over `domain ‖ 0x00 ‖ canonical bytes` of the value **without** its `id`
/// field; `previous`, `coverage` and attestation sit inside the hashed bytes.
pub fn identity(domain: &str, value: &Value) -> Result<String, String> {
    let mut bytes = domain.as_bytes().to_vec();
    bytes.push(0);
    bytes.extend(canonical(&without_id(value))?);
    Ok(content_digest(&bytes))
}

/// Read a stored envelope: strict decode, the schema match, a well-formed id,
/// and the id recomputed over the canonical bytes without the id field. Any
/// failure means the envelope is corrupt — quarantined by the reader, never
/// silently promoted and never silently dropped (ARC-009/D-13).
pub fn verify(bytes: &[u8], schema: &str) -> Result<Value, String> {
    let value = decode(bytes)?;
    let object = value
        .as_object()
        .ok_or_else(|| "an envelope is a JSON object".to_owned())?;
    match object.get("schema").and_then(Value::as_str) {
        Some(found) if found == schema => {}
        Some(found) => return Err(format!("schema {found:?} is not {schema:?}")),
        None => return Err(format!("no schema field, expected {schema:?}")),
    }
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| "no id field".to_owned())?;
    if !valid_id(id) {
        return Err(format!("invalid id {id:?}"));
    }
    let expected = identity(schema, &value)?;
    if id != expected {
        return Err(format!("id {id:?} does not match the envelope's contents"));
    }
    Ok(value)
}

/// Now as an RFC 3339 UTC timestamp with second precision, the shape the
/// contract's golden envelopes carry (`2026-12-28T12:00:00Z`).
pub fn now_rfc3339() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let date = crate::knowledge::date_from_day_number(days);
    let of_day = seconds % 86_400;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        date,
        of_day / 3600,
        (of_day % 3600) / 60,
        of_day % 60
    )
}

/// A person's decision on a node, as the envelope records it. The timestamps
/// are the caller's, so a test pins them; both sit inside the hashed bytes
/// (OQ-3), `recorded_at` being adapter metadata, never an authority or
/// ordering input (ARC-003).
pub struct Decision<'a> {
    /// `accept`, `reject`, `retire` or `confirm`.
    pub action: &'a str,
    /// The node decided on, as it now is (a rejected proposal as it was).
    pub node: &'a Node,
    /// The scope the node lives in.
    pub scope: Scope,
    /// The ids of the current head envelopes of the same subject, which this
    /// envelope links forward; empty for the first.
    pub previous: Vec<String>,
    pub observed_at: &'a str,
    pub recorded_at: &'a str,
}

/// The subject key of an envelope value: its type, scope and identifier
/// joined, so envelopes of the same subject group together and typed
/// subjects with the same identifier string never merge (the contract's
/// `subject_identity` group). `None` when the value has no readable subject.
pub fn subject_key(value: &Value) -> Option<String> {
    let subject = value.get("subject")?.as_object()?;
    let kind = subject.get("type")?.as_str()?;
    let id = subject.get("id")?.as_str()?;
    let scope = subject.get("scope").and_then(Value::as_str).unwrap_or("");
    Some(format!("{kind}:{scope}:{id}"))
}

/// One envelope read from a store, reduced to what the DAG needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub id: String,
    pub subject: String,
    pub previous: Vec<String>,
}

/// The `Seen` of a verified envelope value. An envelope whose subject
/// cannot be read, or whose `previous` holds an entry that is not an
/// envelope id, is refused: a projector quarantines it with a said gap
/// rather than silently filtering what it cannot read (OQ-6 remains open
/// on the exact mapping).
pub fn seen(value: &Value) -> Result<Seen, String> {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| "no id field".to_owned())?
        .to_owned();
    let subject = subject_key(value).ok_or_else(|| "no readable subject".to_owned())?;
    let previous = match value.get("previous") {
        None => Vec::new(),
        Some(Value::Array(ids)) => {
            let mut previous = Vec::new();
            for id in ids {
                match id.as_str().filter(|id| valid_id(id)) {
                    Some(id) => previous.push(id.to_owned()),
                    None => {
                        return Err("a previous entry that is not an envelope id".to_owned());
                    }
                }
            }
            previous
        }
        Some(_) => return Err("a previous field that is not an array".to_owned()),
    };
    Ok(Seen {
        id,
        subject,
        previous,
    })
}

/// The head ids of one subject among `seen`: the ids no other envelope of
/// the same subject names in its `previous`. One head is a chain; more than
/// one is a conflict of hand-made siblings, which a projector says rather
/// than picking a winner (ARC-005) — both are preserved, and a new decision
/// links all of them forward rather than choosing between them.
pub fn heads_for(seen: &[Seen], subject: &str) -> Vec<String> {
    let mine: Vec<&Seen> = seen.iter().filter(|seen| seen.subject == subject).collect();
    let mut heads: Vec<String> = mine.iter().map(|seen| seen.id.clone()).collect();
    for seen in &mine {
        for previous in &seen.previous {
            heads.retain(|head| head != previous);
        }
    }
    heads.sort();
    heads.dedup();
    heads
}

/// Build the decision envelope: the value with its `id` field, and the
/// canonical bytes to store (the compact serialization of the sorted value,
/// `id` included). The id is computed over the value without the `id` field
/// (OQ-3), so adding it changes nothing (the contract's golden case
/// `golden-id-field-excluded-from-its-own-hash`).
pub fn decision_envelope(decision: &Decision) -> Result<(Value, Vec<u8>), String> {
    let node = decision.node;
    let mut payload = Map::new();
    payload.insert(
        "action".to_owned(),
        Value::String(decision.action.to_owned()),
    );
    payload.insert("as_of".to_owned(), Value::String(node.as_of.to_string()));
    payload.insert(
        "kind".to_owned(),
        Value::String(node.kind.name().to_owned()),
    );
    payload.insert(
        "status".to_owned(),
        Value::String(node.status.name().to_owned()),
    );
    payload.insert(
        "supersedes".to_owned(),
        Value::Array(
            node.supersedes
                .iter()
                .map(|id| Value::String(id.clone()))
                .collect(),
        ),
    );
    let mut subject = Map::new();
    subject.insert("id".to_owned(), Value::String(node.id.clone()));
    subject.insert(
        "scope".to_owned(),
        Value::String(decision.scope.name().to_owned()),
    );
    subject.insert(
        "type".to_owned(),
        Value::String("knowledge-node".to_owned()),
    );
    let mut producer = Map::new();
    producer.insert(
        "domain".to_owned(),
        Value::String(PRODUCER_DOMAIN.to_owned()),
    );
    producer.insert(
        "instance".to_owned(),
        Value::String(format!("ohjaa/{}", env!("CARGO_PKG_VERSION"))),
    );
    let mut coverage = Map::new();
    coverage.insert("gaps".to_owned(), Value::Array(Vec::new()));
    coverage.insert("state".to_owned(), Value::String("complete".to_owned()));
    let mut value = Map::new();
    value.insert("coverage".to_owned(), Value::Object(coverage));
    value.insert(
        "observed_at".to_owned(),
        Value::String(decision.observed_at.to_owned()),
    );
    value.insert("payload".to_owned(), Value::Object(payload));
    if !decision.previous.is_empty() {
        value.insert(
            "previous".to_owned(),
            Value::Array(
                decision
                    .previous
                    .iter()
                    .map(|id| Value::String(id.clone()))
                    .collect(),
            ),
        );
    }
    value.insert("producer".to_owned(), Value::Object(producer));
    value.insert(
        "recorded_at".to_owned(),
        Value::String(decision.recorded_at.to_owned()),
    );
    value.insert(
        "schema".to_owned(),
        Value::String(DECISION_SCHEMA.to_owned()),
    );
    value.insert("subject".to_owned(), Value::Object(subject));
    let mut value = Value::Object(value);
    let id = identity(DECISION_SCHEMA, &value)?;
    value
        .as_object_mut()
        .expect("the envelope is an object")
        .insert("id".to_owned(), Value::String(id));
    let bytes = canonical(&value)?;
    Ok((value, bytes))
}

/// The file name of an envelope: its id, so the store is content-addressed
/// and every decision is a new immutable file, never an edit (ARC-004).
pub fn file_name(id: &str) -> String {
    format!("{id}.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use knowledge_node::Date;

    /// The contract's golden group, pinned verbatim from false-brain
    /// `agent-tooling/contracts/envelope.v1.vectors.json` (2026-12-28): the
    /// domain is the contract's own schema ID, so these vectors check this
    /// implementation against the contract's bytes, not against itself.
    const GOLDEN_DOMAIN: &str = "false-protocol/envelope.v1";

    fn golden_input() -> Value {
        decode(
            br#"{"schema":"false-protocol/envelope.v1","producer":{"domain":"false-systems/sykli","instance":"review-1"},"subject":{"type":"tree","id":"cafe02da4b"},"observed_at":"2026-12-28T12:00:00Z","recorded_at":"2026-12-28T12:00:01Z","payload":{"verdict":"passed"},"coverage":{"state":"complete","gaps":[]}}"#,
        )
        .unwrap()
    }

    #[test]
    fn golden_minimal_envelope() {
        let value = golden_input();
        assert_eq!(
            String::from_utf8(canonical(&value).unwrap()).unwrap(),
            r#"{"coverage":{"gaps":[],"state":"complete"},"observed_at":"2026-12-28T12:00:00Z","payload":{"verdict":"passed"},"producer":{"domain":"false-systems/sykli","instance":"review-1"},"recorded_at":"2026-12-28T12:00:01Z","schema":"false-protocol/envelope.v1","subject":{"id":"cafe02da4b","type":"tree"}}"#
        );
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:bf69914b999ddc8bc8129e7f0d19b364351c368f47b35a99b7638b68600620eb"
        );
    }

    #[test]
    fn golden_subject_type_changes_the_id() {
        let mut value = golden_input();
        value["subject"]["type"] = Value::String("commit".to_owned());
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:eef582e693969329f95fa97f08deb712b9c3ed56b3bcced1749014c803913f71"
        );
    }

    #[test]
    fn golden_non_utf8_payload_as_byte_array() {
        let mut value = golden_input();
        value["payload"] = decode(br#"{"data":[0,255,10]}"#).unwrap();
        assert_eq!(
            String::from_utf8(canonical(&value["payload"]).unwrap()).unwrap(),
            r#"{"data":[0,255,10]}"#
        );
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:148b220e96aba1d9270c603a5e8f67f93713417c0f1d65a014b8aceddd89559a"
        );
    }

    #[test]
    fn golden_id_field_excluded_from_its_own_hash() {
        let mut value = golden_input();
        value["id"] = Value::String(
            "sha256:bf69914b999ddc8bc8129e7f0d19b364351c368f47b35a99b7638b68600620eb".to_owned(),
        );
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:bf69914b999ddc8bc8129e7f0d19b364351c368f47b35a99b7638b68600620eb"
        );
    }

    #[test]
    fn golden_previous_field_inside_hash() {
        let mut value = golden_input();
        value["previous"] = Value::Array(vec![Value::String(
            "sha256:0000000000000000000000000000000000000000000000000000000000000000".to_owned(),
        )]);
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:67f90b3925ce2c4f07e16860edbf8a665c373afc7b217bdf7f4d530691d0092d"
        );
    }

    #[test]
    fn golden_coverage_change_changes_the_id() {
        let mut value = golden_input();
        value["coverage"] =
            decode(br#"{"state":"partial","gaps":[{"kind":"unreadable"}]}"#).unwrap();
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:7cbc0362eb637e789ac024ca5c59e392f60cdc241aa98bdc469dba92ed2248a3"
        );
    }

    #[test]
    fn golden_attestation_field_inside_hash() {
        let mut value = golden_input();
        value["attestation"] = decode(br#"{"kind":"person-review","by":"yair"}"#).unwrap();
        assert_eq!(
            identity(GOLDEN_DOMAIN, &value).unwrap(),
            "sha256:3659e74000398fea8736513dddb90feb466413e58e2cdf4fc5b9628cce6ab0c9"
        );
    }

    // ---- the canonicalization group -------------------------------------

    #[test]
    fn key_order_is_sorted_at_every_depth() {
        let value = decode(br#"{"b":1,"a":2,"c":{"z":0,"y":1}}"#).unwrap();
        assert_eq!(
            String::from_utf8(canonical(&value).unwrap()).unwrap(),
            r#"{"a":2,"b":1,"c":{"y":1,"z":0}}"#
        );
    }

    #[test]
    fn duplicate_keys_are_rejected() {
        assert!(decode(br#"{"a":1,"a":2}"#).is_err());
        assert!(decode(br#"{"a":{"x":1,"x":2}}"#).is_err());
        assert!(decode(br#"[{"a":1,"a":2}]"#).is_err());
    }

    #[test]
    fn floating_point_numbers_are_rejected() {
        assert!(decode(br#"{"a":1.5}"#).is_err());
        assert!(decode(br#"{"a":{"b":2.0}}"#).is_err());
        // The producer-side guard binds native values too, which JSON text
        // cannot carry NaN or Infinity as.
        let mut value = golden_input();
        value["payload"] = Value::from(1.5);
        assert!(canonical(&value).is_err());
        assert!(identity(GOLDEN_DOMAIN, &value).is_err());
    }

    #[test]
    fn a_document_must_be_valid_utf8() {
        assert!(decode(&[0xFF, 0xFE, 0x00]).is_err());
    }

    #[test]
    fn domain_separation() {
        let value = golden_input();
        let one = identity(GOLDEN_DOMAIN, &value).unwrap();
        // The same canonical bytes under another schema never collide.
        assert_ne!(
            identity("ohjaa-knowledge-decision.v1", &value).unwrap(),
            one
        );
        // The same domain and bytes always agree.
        assert_eq!(identity(GOLDEN_DOMAIN, &value).unwrap(), one);
    }

    // ---- the decision envelope ------------------------------------------

    fn node() -> Node {
        Node {
            id: "answer-first".to_owned(),
            kind: knowledge_node::Kind::Decision,
            status: knowledge_node::Status::Current,
            as_of: Date::new(2026, 12, 28).unwrap(),
            origin: vec!["the origin, never in the envelope".to_owned()],
            supersedes: vec!["older-node".to_owned()],
            refines: None,
            holds_while: Vec::new(),
            body: "Answer first. Raw text, never in the envelope.".to_owned(),
        }
    }

    fn decision<'a>(node: &'a Node, previous: Vec<String>) -> Decision<'a> {
        Decision {
            action: "accept",
            node,
            scope: Scope::Mine,
            previous,
            observed_at: "2026-12-28T12:00:00Z",
            recorded_at: "2026-12-28T12:00:01Z",
        }
    }

    #[test]
    fn the_decision_envelope_carries_safe_identifiers_only() {
        let node = node();
        let (value, bytes) = decision_envelope(&decision(&node, Vec::new())).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        // X-6: no raw text and no absolute paths in the envelope (the
        // producer domain is a repository name, not a path).
        assert!(!text.contains("Answer first"), "{text}");
        assert!(!text.contains("the origin"), "{text}");
        assert!(!text.contains("/Users"), "{text}");
        assert_eq!(value["schema"], Value::String(DECISION_SCHEMA.to_owned()));
        assert_eq!(
            value["subject"]["type"],
            Value::String("knowledge-node".to_owned())
        );
        assert_eq!(
            value["subject"]["id"],
            Value::String("answer-first".to_owned())
        );
        assert_eq!(value["subject"]["scope"], Value::String("mine".to_owned()));
        assert_eq!(
            value["payload"]["action"],
            Value::String("accept".to_owned())
        );
        assert_eq!(
            value["payload"]["kind"],
            Value::String("decision".to_owned())
        );
        assert_eq!(
            value["payload"]["status"],
            Value::String("current".to_owned())
        );
        assert_eq!(
            value["payload"]["as_of"],
            Value::String("2026-12-28".to_owned())
        );
        assert_eq!(
            value["payload"]["supersedes"],
            Value::Array(vec![Value::String("older-node".to_owned())])
        );
        assert!(value.get("previous").is_none(), "no previous when empty");
        // The stored bytes are the canonical form, and the id verifies.
        let id = value["id"].as_str().unwrap().to_owned();
        assert!(valid_id(&id));
        assert_eq!(verify(&bytes, DECISION_SCHEMA).unwrap(), value);
        assert_eq!(identity(DECISION_SCHEMA, &value).unwrap(), id);
    }

    #[test]
    fn previous_sits_inside_the_hashed_bytes() {
        let node = node();
        let (first, _) = decision_envelope(&decision(&node, Vec::new())).unwrap();
        let first_id = first["id"].as_str().unwrap().to_owned();
        let (second, _) = decision_envelope(&decision(&node, vec![first_id.clone()])).unwrap();
        let second_id = second["id"].as_str().unwrap().to_owned();
        assert_ne!(first_id, second_id, "previous changes the id (OQ-3)");
        assert_eq!(
            second["previous"],
            Value::Array(vec![Value::String(first_id.clone())])
        );
        // The chain reads back: the second envelope's head is itself, and the
        // first is named in its previous.
        let envelopes = vec![seen(&first).unwrap(), seen(&second).unwrap()];
        let subject = subject_key(&second).unwrap();
        assert_eq!(heads_for(&envelopes, &subject), vec![second_id]);
    }

    #[test]
    fn sibling_heads_are_all_heads() {
        // Two hand-made envelopes of one subject, neither naming the other:
        // a conflict a projector says, never a winner it picks (ARC-005).
        let node = node();
        let (a, _) = decision_envelope(&decision(&node, Vec::new())).unwrap();
        let mut other = decision(&node, Vec::new());
        other.recorded_at = "2026-12-28T12:00:02Z";
        let (b, _) = decision_envelope(&other).unwrap();
        let envelopes = vec![seen(&a).unwrap(), seen(&b).unwrap()];
        let subject = subject_key(&a).unwrap();
        let mut heads = heads_for(&envelopes, &subject);
        heads.sort();
        let mut expected = vec![
            a["id"].as_str().unwrap().to_owned(),
            b["id"].as_str().unwrap().to_owned(),
        ];
        expected.sort();
        assert_eq!(heads, expected, "both siblings are preserved as heads");
        // A new decision links both forward, merging rather than choosing.
        let (merged, _) = decision_envelope(&decision(&node, heads.clone())).unwrap();
        let envelopes = vec![seen(&a).unwrap(), seen(&b).unwrap(), seen(&merged).unwrap()];
        assert_eq!(
            heads_for(&envelopes, &subject),
            vec![merged["id"].as_str().unwrap().to_owned()]
        );
    }

    #[test]
    fn typed_subjects_with_the_same_identifier_are_distinct() {
        let node = node();
        let (mine, _) = decision_envelope(&decision(&node, Vec::new())).unwrap();
        let mut other = decision(&node, Vec::new());
        other.scope = Scope::Machine;
        let (machine, _) = decision_envelope(&other).unwrap();
        assert_ne!(
            subject_key(&mine).unwrap(),
            subject_key(&machine).unwrap(),
            "the same node id in two scopes is two subjects"
        );
        assert_ne!(mine["id"], machine["id"]);
    }

    #[test]
    fn a_corrupt_envelope_is_refused() {
        let node = node();
        let (value, bytes) = decision_envelope(&decision(&node, Vec::new())).unwrap();
        // A tampered payload no longer matches its id.
        let mut tampered = value.clone();
        tampered["payload"]["status"] = Value::String("retired".to_owned());
        let tampered = canonical(&tampered).unwrap();
        assert!(verify(&tampered, DECISION_SCHEMA).is_err());
        // Another schema fails closed (ARC-007).
        assert!(verify(&bytes, "other-schema.v1").is_err());
        // Not an object, no id, a malformed id.
        assert!(verify(br#"[1,2]"#, DECISION_SCHEMA).is_err());
        assert!(verify(
            br#"{"schema":"ohjaa-knowledge-decision.v1"}"#,
            DECISION_SCHEMA
        )
        .is_err());
        let mut bad_id = value.clone();
        bad_id["id"] = Value::String("sha256:XYZ".to_owned());
        assert!(verify(&canonical(&bad_id).unwrap(), DECISION_SCHEMA).is_err());
        // Duplicate keys and floats are refused at read time too.
        assert!(verify(br#"{"a":1,"a":2}"#, DECISION_SCHEMA).is_err());
    }

    #[test]
    fn envelope_file_names_are_their_ids() {
        let id = "sha256:bf69914b999ddc8bc8129e7f0d19b364351c368f47b35a99b7638b68600620eb";
        assert_eq!(file_name(id), format!("{id}.json"));
        assert!(valid_id(id));
        assert!(!valid_id("sha256:short"));
        assert!(!valid_id(
            "bf69914b999ddc8bc8129e7f0d19b364351c368f47b35a99b7638b68600620eb"
        ));
        assert!(!valid_id(
            "sha256:BF69914B999DDC8BC8129E7F0D19B364351C368F47B35A99B7638B68600620EB"
        ));
    }
}
