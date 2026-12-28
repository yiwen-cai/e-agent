use super::*;
use crate::notifications::{Feedback, Kind, Level, Notification, Source};

impl Desktop {
    pub(crate) fn local_error(&mut self, text: impl Into<String>) {
        self.report(Notification::new(
            Source::Local,
            Kind::Transient,
            Level::Error,
            None,
            text,
        ));
    }

    pub(crate) fn input_error(&mut self, key: Key, text: impl Into<String>) {
        self.report(Notification::new(
            Source::Local,
            Kind::Input,
            Level::Error,
            Some(key),
            text,
        ));
    }

    pub(crate) fn report(&mut self, notice: Notification) {
        if notice.text.trim().is_empty() {
            return;
        }
        let now = Instant::now();
        match notice.kind {
            Kind::Input | Kind::Draft | Kind::Dictation => {
                if let Some(chat) = notice.chat.and_then(|key| self.attachment_owner(key)) {
                    chat.set_feedback(Some(Feedback::new(notice, now)));
                }
                return;
            }
            Kind::Startup => {
                if let Some(setup) = self.setup.as_mut().filter(|setup| setup.first) {
                    setup.error = Some(notice.text);
                    return;
                }
            }
            Kind::Device => self.finish_failed_device_operation(),
            Kind::Stop => {
                if let Some(chat) = notice.chat.and_then(|key| self.chats.get_mut(&key)) {
                    chat.session.stopping = false;
                }
            }
            Kind::Transient => {}
        }
        let label = match notice.chat {
            Some(key) if self.chats.contains_key(&key) => Some(self.title(key)),
            Some(_) => return, // Retired subscription.
            None => None,
        };
        self.toasts.push(notice, label, now);
    }

    pub(crate) fn wake_notifications(&mut self, deadline: Option<Instant>, cx: &mut Context<Self>) {
        if self.notice_wake.as_ref().map(|(due, _)| *due) == deadline {
            return;
        }
        self.notice_wake = deadline.map(|due| {
            let task = cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(due.saturating_duration_since(Instant::now()))
                    .await;
                let _ = view.update(cx, |_, cx| cx.notify());
            });
            (due, task)
        });
    }

    pub(crate) fn notify_system(
        &mut self,
        key: Key,
        kind: crate::system_notifications::EventKind,
        w: &Window,
    ) {
        if !crate::system_notifications::should_dispatch(
            self.system_notifications,
            self.demo,
            w.is_window_active(),
        ) {
            return;
        }
        let Some(chat) = self.chats.get(&key) else {
            return;
        };
        let session_id = chat.session.info.id.clone();
        if session_id.is_empty() {
            return;
        }
        let alert = crate::system_notifications::Alert {
            session_id,
            title: self.title(key),
            kind,
        };
        let content = crate::system_notifications::format_alert(&alert);
        #[cfg(target_os = "macos")]
        if crate::macos::notifications::post(&content) {
            self.system_notifier.record_delivered(content.identifier);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = content;
    }

    pub(crate) fn clear_system_notifications(&mut self) {
        let identifiers = self.system_notifier.take_all();
        #[cfg(target_os = "macos")]
        crate::macos::notifications::clear(&identifiers);
        #[cfg(not(target_os = "macos"))]
        let _ = identifiers;
    }

    pub(crate) fn clear_current_system_notification(&mut self) {
        let Some(session_id) = self
            .chats
            .get(&self.current)
            .map(|c| c.session.info.id.clone())
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        self.clear_session_system_notification(&session_id);
    }

    pub(crate) fn clear_session_system_notification(&mut self, session_id: &str) {
        let Some(identifier) = self.system_notifier.take_for_session(session_id) else {
            return;
        };
        #[cfg(target_os = "macos")]
        crate::macos::notifications::clear(&[identifier]);
        #[cfg(not(target_os = "macos"))]
        let _ = identifier;
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_system_notifications(&mut self, enabled: bool) {
        self.system_notifications = enabled;
        if enabled && !self.demo {
            crate::macos::notifications::request_authorization();
        } else if !enabled {
            self.clear_system_notifications();
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn focus_session_by_id(
        &mut self,
        session_id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_session_system_notification(session_id);
        let key = self
            .chats
            .iter()
            .find(|(_, chat)| chat.session.info.id == session_id)
            .map(|(&key, _)| key);
        if let Some(key) = key {
            self.open_sidebar_session(key, w, cx);
        } else {
            cx.notify();
        }
    }
}
