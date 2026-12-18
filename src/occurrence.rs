//! Emit a `knowledge.proposed` or `knowledge.accepted` occurrence when a
//! person moves knowledge through its life, and nothing else.
//!
//! This is the return of `occurrences` under Leon: ohjaa writes one occurrence
//! when a proposal lands and one when a person accepts it, under the home's
//! `occurrences/` (knowledge is scoped, not repo-bound), local-only. The
//! timestamp and the bounded write come from the protocol.

use false_protocol::occurrence::{Occurrence, Outcome, Severity};

/// The `knowledge.proposed` occurrence for one accepted proposal.
pub(crate) fn knowledge_proposed(id: &str, scope: &str, kind: &str) -> Result<Occurrence, String> {
    let builder = Occurrence::new("ohjaa", "knowledge.proposed")
        .with_id(format!("{scope}-{id}"))
        .with_timestamp(false_protocol::occurrence::timestamp_now())
        .with_schema("sdlc.knowledge.proposed", "1")
        .severity(Severity::Info)
        .outcome(Outcome::Success)
        .with_correlation_key(id)
        .with_data(serde_json::json!({ "id": id, "scope": scope, "kind": kind }));
    builder.build().map_err(|error| error.to_string())
}

/// The `knowledge.accepted` occurrence for one accepted proposal.
pub(crate) fn knowledge_accepted(id: &str, scope: &str) -> Result<Occurrence, String> {
    Occurrence::new("ohjaa", "knowledge.accepted")
        .with_id(format!("{scope}-{id}"))
        .with_timestamp(false_protocol::occurrence::timestamp_now())
        .with_schema("sdlc.knowledge.accepted", "1")
        .severity(Severity::Info)
        .outcome(Outcome::Success)
        .with_correlation_key(id)
        .with_data(serde_json::json!({ "id": id, "scope": scope }))
        .build()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proposal_names_its_scope_and_kind() {
        let occurrence = knowledge_proposed("lesson-1", "repo", "lesson").unwrap();
        assert_eq!(occurrence.source, "ohjaa");
        assert_eq!(occurrence.occurrence_type.as_str(), "knowledge.proposed");
        assert_eq!(occurrence.id, "repo-lesson-1");
        assert_eq!(occurrence.correlation_keys, vec!["lesson-1"]);
        assert_eq!(occurrence.data.as_ref().unwrap()["kind"], "lesson");
    }

    #[test]
    fn an_accept_names_its_scope() {
        let occurrence = knowledge_accepted("lesson-1", "repo").unwrap();
        assert_eq!(occurrence.occurrence_type.as_str(), "knowledge.accepted");
        assert_eq!(occurrence.id, "repo-lesson-1");
    }
}
