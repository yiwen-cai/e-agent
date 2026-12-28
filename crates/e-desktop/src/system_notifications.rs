use crate::{
    i18n::tr,
    port::{DecisionReview, QuestionPrompt, Status},
};
use std::collections::HashSet;

const IDENTIFIER_PREFIX: &str = "e-desktop.session.";
const MAX_DETAIL_CHARS: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EventKind {
    Completed,
    Failed,
    Decision { detail: Option<String> },
    Questions { count: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Alert {
    pub session_id: String,
    pub title: String,
    pub kind: EventKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AlertContent {
    pub identifier: String,
    pub thread_id: String,
    pub title: String,
    pub body: String,
}

pub(crate) fn notification_identifier(session_id: &str) -> String {
    format!("{IDENTIFIER_PREFIX}{session_id}")
}

pub(crate) fn session_id_from_identifier(identifier: &str) -> Option<&str> {
    identifier
        .strip_prefix(IDENTIFIER_PREFIX)
        .filter(|id| !id.is_empty())
}

fn compact_text(text: &str) -> Option<String> {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.is_empty() {
        return None;
    }
    let mut chars = joined.chars();
    let truncated: String = chars.by_ref().take(MAX_DETAIL_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

pub(crate) fn review_detail(review: &DecisionReview) -> Option<String> {
    match review {
        DecisionReview::Standard(text) | DecisionReview::Recovery(text) => {
            compact_text(&text.heading)
                .or_else(|| text.tool.as_ref().and_then(|t| compact_text(&t.source)))
                .or_else(|| compact_text(&text.details))
        }
        DecisionReview::WorkspaceTrust { workspace } => compact_text(workspace),
    }
}

pub(crate) fn format_alert(alert: &Alert) -> AlertContent {
    let title = compact_text(&alert.title).unwrap_or_else(|| "e Desktop".into());
    let body = match &alert.kind {
        EventKind::Completed => tr("回复已完成", "Reply completed").into(),
        EventKind::Failed => tr("执行出错，请查看详情", "Execution failed. Open to inspect.").into(),
        EventKind::Decision { detail: Some(detail) } => format!(
            "{}: {detail}",
            tr("等待审批", "Approval needed")
        ),
        EventKind::Decision { detail: None } => {
            tr("等待你的审批决策", "Waiting for your approval").into()
        }
        EventKind::Questions { count } if *count > 1 => {
            let suffix = tr("个问题等待你的回答", "questions waiting for your answer");
            format!("{count} {suffix}")
        }
        EventKind::Questions { .. } => tr("有新问题等待你的回答", "Waiting for your answer").into(),
    };
    AlertContent {
        identifier: notification_identifier(&alert.session_id),
        thread_id: alert.session_id.clone(),
        title,
        body,
    }
}

pub(crate) fn evaluate_state_transition(
    synchronized: bool,
    previous: Status,
    next: Status,
) -> Option<EventKind> {
    if !synchronized {
        return None;
    }
    if next == Status::Unread && previous != Status::Unread {
        return Some(EventKind::Completed);
    }
    if next == Status::Failed
        && matches!(
            previous,
            Status::Working | Status::ChildrenOnly | Status::Blocked
        )
    {
        return Some(EventKind::Failed);
    }
    None
}

pub(crate) fn evaluate_decision(
    synchronized: bool,
    previous_id: Option<u64>,
    next: Option<(u64, &DecisionReview)>,
) -> Option<EventKind> {
    if !synchronized {
        return None;
    }
    let (id, review) = next?;
    if previous_id == Some(id) {
        return None;
    }
    Some(EventKind::Decision {
        detail: review_detail(review),
    })
}

pub(crate) fn evaluate_questions(
    synchronized: bool,
    previous_nonce: Option<u64>,
    next: Option<&QuestionPrompt>,
) -> Option<EventKind> {
    if !synchronized {
        return None;
    }
    let prompt = next.filter(|p| !p.questions.is_empty())?;
    if previous_nonce == Some(prompt.nonce) {
        return None;
    }
    Some(EventKind::Questions {
        count: prompt.questions.len(),
    })
}

pub(crate) fn should_dispatch(enabled: bool, demo: bool, window_active: bool) -> bool {
    enabled && !demo && !window_active
}

#[derive(Default)]
pub(crate) struct SystemNotifier {
    delivered: HashSet<String>,
}

impl SystemNotifier {
    pub(crate) fn record_delivered(&mut self, identifier: String) {
        self.delivered.insert(identifier);
    }

    pub(crate) fn take_for_session(&mut self, session_id: &str) -> Option<String> {
        let id = notification_identifier(session_id);
        self.delivered.take(&id)
    }

    pub(crate) fn take_all(&mut self) -> Vec<String> {
        self.delivered.drain().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::ReviewText;

    #[test]
    fn ignores_state_and_decisions_before_initial_sync() {
        assert_eq!(
            evaluate_state_transition(false, Status::Working, Status::Unread),
            None
        );
        assert_eq!(
            evaluate_state_transition(false, Status::Working, Status::Failed),
            None
        );
        let review = DecisionReview::Standard(ReviewText::from("run shell command"));
        assert_eq!(evaluate_decision(false, None, Some((1, &review))), None);
        let prompt = QuestionPrompt {
            nonce: 7,
            source: None,
            questions: vec![e_runtime::agent::Question {
                id: "q1".into(),
                header: Some("Choice".into()),
                question: "Continue?".into(),
                options: None,
                multi_select: false,
                allow_other: true,
            }],
            cancellable: true,
        };
        assert_eq!(evaluate_questions(false, None, Some(&prompt)), None);
    }

    #[test]
    fn notifies_only_on_meaningful_live_state_transitions() {
        assert_eq!(
            evaluate_state_transition(true, Status::Working, Status::Unread),
            Some(EventKind::Completed)
        );
        assert_eq!(
            evaluate_state_transition(true, Status::ChildrenOnly, Status::Unread),
            Some(EventKind::Completed)
        );
        assert_eq!(
            evaluate_state_transition(true, Status::Unread, Status::Unread),
            None
        );
        assert_eq!(
            evaluate_state_transition(true, Status::Working, Status::Idle),
            None
        );
        assert_eq!(
            evaluate_state_transition(true, Status::Working, Status::Failed),
            Some(EventKind::Failed)
        );
        assert_eq!(
            evaluate_state_transition(true, Status::Idle, Status::Failed),
            None
        );
        assert_eq!(
            evaluate_state_transition(true, Status::Failed, Status::Failed),
            None
        );
    }

    #[test]
    fn deduplicates_repeated_decision_and_question_events() {
        let review = DecisionReview::Standard(ReviewText {
            heading: "Approve shell command".into(),
            details: "cargo test".into(),
            tool: None,
        });
        assert_eq!(
            evaluate_decision(true, None, Some((42, &review))),
            Some(EventKind::Decision {
                detail: Some("Approve shell command".into()),
            })
        );
        assert_eq!(evaluate_decision(true, Some(42), Some((42, &review))), None);
        assert_eq!(evaluate_decision(true, Some(42), None), None);

        let prompt = QuestionPrompt {
            nonce: 9,
            source: None,
            questions: vec![e_runtime::agent::Question {
                id: "q1".into(),
                header: Some("Plan".into()),
                question: "Pick one".into(),
                options: None,
                multi_select: false,
                allow_other: false,
            }],
            cancellable: true,
        };
        assert_eq!(
            evaluate_questions(true, None, Some(&prompt)),
            Some(EventKind::Questions { count: 1 })
        );
        assert_eq!(evaluate_questions(true, Some(9), Some(&prompt)), None);

        let empty = QuestionPrompt {
            questions: vec![],
            ..prompt
        };
        assert_eq!(evaluate_questions(true, None, Some(&empty)), None);
    }

    #[test]
    fn dispatches_only_when_enabled_live_and_backgrounded() {
        assert!(should_dispatch(true, false, false));
        assert!(!should_dispatch(false, false, false));
        assert!(!should_dispatch(true, true, false));
        assert!(!should_dispatch(true, false, true));
    }

    #[test]
    fn tracks_and_drains_delivered_notifications() {
        let mut notifier = SystemNotifier::default();
        let a = notification_identifier("s1");
        let b = notification_identifier("s2");
        notifier.record_delivered(a.clone());
        notifier.record_delivered(b.clone());

        assert_eq!(notifier.take_for_session("s1"), Some(a));
        assert_eq!(notifier.take_for_session("s1"), None);
        assert_eq!(notifier.take_all(), vec![b]);
        assert!(notifier.take_all().is_empty());
    }

    #[test]
    fn formats_alert_with_fallback_title_and_stable_identifier() {
        let content = format_alert(&Alert {
            session_id: "sess-123".into(),
            title: "   ".into(),
            kind: EventKind::Completed,
        });
        assert_eq!(content.identifier, "e-desktop.session.sess-123");
        assert_eq!(
            session_id_from_identifier(&content.identifier),
            Some("sess-123")
        );
        assert_eq!(session_id_from_identifier("other.id"), None);
        assert_eq!(session_id_from_identifier("e-desktop.session."), None);
        assert_eq!(content.thread_id, "sess-123");
        assert_eq!(content.title, "e Desktop");
        assert!(!content.body.is_empty());
    }
}
