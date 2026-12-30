use super::{InteractionAnswer, InteractionOutcome, InteractionStatus};

/// The question belongs to this conversation, even if its answer arrives late.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QuestionIdentity {
    pub(crate) conversation: u64,
    pub(crate) request: u64,
}

/// Receiving an answer is distinct from assuming one after a deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuestionAnswerSource {
    User,
    Recommendation,
    Cancelled,
    Unavailable,
    Unexpected,
}

impl QuestionAnswerSource {
    pub(super) fn of(outcome: &Result<InteractionOutcome, InteractionStatus>) -> Self {
        match outcome {
            Ok(InteractionOutcome::Question(Some(InteractionAnswer::Recommended(_)))) => {
                Self::Recommendation
            }
            Ok(InteractionOutcome::Question(Some(_))) => Self::User,
            Ok(InteractionOutcome::Question(None)) | Err(InteractionStatus::Cancelled) => {
                Self::Cancelled
            }
            Err(InteractionStatus::Noninteractive) => Self::Unavailable,
            _ => Self::Unexpected,
        }
    }
}

/// A local answer consumed at a safe boundary, without provider-delivery proof.
#[derive(Debug)]
pub(crate) struct CompletedQuestion {
    pub(crate) identity: QuestionIdentity,
    pub(crate) question: String,
    pub(crate) answer: String,
    pub(crate) source: QuestionAnswerSource,
}

impl CompletedQuestion {
    /// Keep the established model note, separate from the human history receipt.
    pub(crate) fn harness_note(&self) -> String {
        format!(
            "Question #{}: {}\n{}",
            self.identity.request, self.question, self.answer
        )
    }

    /// Ordinary transcript history records receipt, never provider consumption.
    pub(crate) fn history_receipt(&self) -> String {
        let title = match self.source {
            QuestionAnswerSource::User => "Answer received",
            QuestionAnswerSource::Recommendation => "Recommendation assumed",
            QuestionAnswerSource::Cancelled => "Question cancelled",
            QuestionAnswerSource::Unavailable => "Question unavailable",
            QuestionAnswerSource::Unexpected => "Question unresolved",
        };
        format!("{title}\n{}\n{}", self.question, self.answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(source: QuestionAnswerSource) -> CompletedQuestion {
        CompletedQuestion {
            identity: QuestionIdentity {
                conversation: 7,
                request: 12,
            },
            question: "Which format?".into(),
            answer: "Selected: CSV".into(),
            source,
        }
    }

    #[test]
    fn local_question_receipt_keeps_human_text_separate_from_request_identity() {
        let answer = result(QuestionAnswerSource::User);
        assert_eq!(
            answer.harness_note(),
            "Question #12: Which format?\nSelected: CSV"
        );
        assert_eq!(
            answer.history_receipt(),
            "Answer received\nWhich format?\nSelected: CSV"
        );
        assert!(!answer.history_receipt().contains("delivered"));
        assert_ne!(
            answer.identity,
            QuestionIdentity {
                conversation: 8,
                request: 12
            }
        );
        assert_ne!(
            answer.identity,
            QuestionIdentity {
                conversation: 7,
                request: 13
            }
        );
    }

    #[test]
    fn assumed_and_cancelled_question_receipts_never_claim_a_user_answer() {
        for (source, title) in [
            (
                QuestionAnswerSource::Recommendation,
                "Recommendation assumed",
            ),
            (QuestionAnswerSource::Cancelled, "Question cancelled"),
            (QuestionAnswerSource::Unavailable, "Question unavailable"),
            (QuestionAnswerSource::Unexpected, "Question unresolved"),
        ] {
            let receipt = result(source).history_receipt();
            assert!(receipt.starts_with(title));
            assert!(!receipt.starts_with("Answer received"));
        }
    }

    #[test]
    fn question_answer_source_retains_the_original_response_semantics() {
        assert_eq!(
            QuestionAnswerSource::of(&Ok(InteractionOutcome::Question(Some(
                InteractionAnswer::Choices(vec![0])
            )))),
            QuestionAnswerSource::User
        );
        assert_eq!(
            QuestionAnswerSource::of(&Ok(InteractionOutcome::Question(Some(
                InteractionAnswer::Recommended(0)
            )))),
            QuestionAnswerSource::Recommendation
        );
        assert_eq!(
            QuestionAnswerSource::of(&Ok(InteractionOutcome::Question(None))),
            QuestionAnswerSource::Cancelled
        );
        assert_eq!(
            QuestionAnswerSource::of(&Err(InteractionStatus::Cancelled)),
            QuestionAnswerSource::Cancelled
        );
        assert_eq!(
            QuestionAnswerSource::of(&Err(InteractionStatus::Noninteractive)),
            QuestionAnswerSource::Unavailable
        );
    }
}
