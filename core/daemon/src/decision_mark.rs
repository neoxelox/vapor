//! The mark of a question: one short text for all that a user reads in
//! it and that decides what an answer does. Two reads of a question
//! give the same mark only while the question is the same. The daemon
//! rewrites an open question in place, under its number, and the user
//! can turn the trash off, so the number alone does not say which
//! question an answer is about. Design:
//! `docs/architecture/data-flow.md` §Decisions.

use crate::decision_loss::{Trashes, of_option};
use crate::state_db::DecisionRecord;

/// The mark of `record`, with what each option loses by `trashes`. The
/// times of the question are no part of it.
pub fn of_question(record: &DecisionRecord, trashes: Trashes) -> String {
    let options = record
        .options
        .iter()
        .map(|option| {
            let loss = of_option(&record.kind, &option.key, &record.evidence, trashes);
            [&option.key, &option.label, loss.as_str()]
        })
        .collect::<Vec<_>>();
    let read = serde_json::json!([
        record.kind,
        record.scope.label(),
        record.path.as_deref().map(|path| path.to_string_lossy()),
        record.question,
        options,
        record.evidence,
    ]);
    crate::trash::mark_of(vec![read.to_string().into_bytes()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_db::{DecisionOption, DecisionScope};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};
    use vapor_shared::constants::decision::{KIND_TYPE_MISMATCH, OPTION_PREFER_CLOUD};

    const KEPT: Trashes = Trashes {
        device: true,
        cloud: true,
    };

    fn question() -> DecisionRecord {
        DecisionRecord {
            id: 3,
            kind: KIND_TYPE_MISMATCH.to_string(),
            scope: DecisionScope::Path,
            path: Some(PathBuf::from("/home/sam/Photos/trip")),
            question: "A file or a folder?".to_string(),
            options: vec![DecisionOption {
                key: OPTION_PREFER_CLOUD.to_string(),
                label: "Keep the one in the cloud".to_string(),
            }],
            evidence: serde_json::json!({ "local": "file", "files": [{ "sizeBytes": 3 }] }),
            created_at: SystemTime::UNIX_EPOCH,
            resolved_at: None,
            choice: None,
            applied_at: None,
        }
    }

    #[test]
    fn the_mark_changes_with_each_part_that_a_user_reads_and_with_nothing_else() {
        type Change = fn(&mut DecisionRecord);
        let mark = of_question(&question(), KEPT);
        assert_eq!(mark.len(), 16, "{mark}");

        let changes: [(&str, Change); 8] = [
            ("the kind", |asked| asked.kind = "conflict".to_string()),
            ("the scope", |asked| asked.scope = DecisionScope::Profile),
            ("the path", |asked| asked.path = None),
            ("the question", |asked| asked.question.push('?')),
            ("a key", |asked| asked.options[0].key.push('2')),
            ("a label", |asked| asked.options[0].label.push('2')),
            ("an option more", |asked| {
                asked.options.push(asked.options[0].clone());
            }),
            ("the evidence", |asked| {
                asked.evidence["files"][0]["sizeBytes"] = 4.into();
            }),
        ];
        for (what, change) in changes {
            let mut asked = question();
            change(&mut asked);
            assert_ne!(of_question(&asked, KEPT), mark, "{what}");
        }

        // Only the trash that an option uses counts.
        for (device, cloud, same) in [(false, true, false), (true, false, true)] {
            assert_eq!(
                of_question(&question(), Trashes { device, cloud }) == mark,
                same,
                "device {device}, cloud {cloud}"
            );
        }

        let mut later = question();
        later.created_at += Duration::from_secs(60);
        assert_eq!(of_question(&later, KEPT), mark);
    }
}
