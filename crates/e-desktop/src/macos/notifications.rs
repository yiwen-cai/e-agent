use crate::{
    desktop::Desktop,
    system_notifications::{AlertContent, session_id_from_identifier},
};
use block2::{DynBlock, RcBlock};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, define_class,
    rc::{Retained, autoreleasepool},
    runtime::{Bool, ProtocolObject},
};
use objc2_app_kit::{NSApplication, NSRequestUserAttentionType};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptionNone, UNNotificationPresentationOptions, UNNotificationRequest,
    UNNotificationResponse, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender},
};
use yummy_gpui::kit::*;

static AUTH_REQUESTED: AtomicBool = AtomicBool::new(false);
static WORKER: OnceLock<Option<Sender<WorkerCommand>>> = OnceLock::new();

enum WorkerCommand {
    RequestAuthorization,
    Post(AlertContent),
    Clear(Vec<String>),
}

fn debug_log(message: impl std::fmt::Display) {
    if std::env::var_os("EAGENT_DEBUG_NOTIFICATIONS").is_some() {
        eprintln!("[e-desktop:notifications] {message}");
    }
}

fn worker() -> Option<&'static Sender<WorkerCommand>> {
    WORKER
        .get_or_init(|| {
            if !is_app_bundle() {
                return None;
            }
            let (tx, rx) = mpsc::channel::<WorkerCommand>();
            let spawned = std::thread::Builder::new()
                .name("macos-notifications".into())
                .spawn(move || {
                    let center =
                        autoreleasepool(|_| UNUserNotificationCenter::currentNotificationCenter());
                    for cmd in rx {
                        autoreleasepool(|_| match cmd {
                            WorkerCommand::RequestAuthorization => {
                                request_authorization_on(&center);
                            }
                            WorkerCommand::Post(alert) => {
                                request_authorization_on(&center);
                                post_on(&center, &alert);
                            }
                            WorkerCommand::Clear(identifiers) => {
                                clear_on(&center, &identifiers);
                            }
                        });
                    }
                });
            match spawned {
                Ok(_) => Some(tx),
                Err(error) => {
                    debug_log(format!("worker spawn failed: {error}"));
                    None
                }
            }
        })
        .as_ref()
}

fn request_authorization_on(center: &UNUserNotificationCenter) {
    if AUTH_REQUESTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
    let handler = RcBlock::new(|granted: Bool, error: *mut NSError| {
        if let Some(error) = unsafe { error.as_ref() } {
            debug_log(format!(
                "authorization error: {}",
                error.localizedDescription()
            ));
        } else {
            debug_log(format!("authorization granted={}", granted.as_bool()));
        }
    });
    center.requestAuthorizationWithOptions_completionHandler(options, &handler);
}

fn post_on(center: &UNUserNotificationCenter, alert: &AlertContent) {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&alert.title));
    content.setBody(&NSString::from_str(&alert.body));
    content.setThreadIdentifier(&NSString::from_str(&alert.thread_id));
    content.setSound(Some(&UNNotificationSound::defaultSound()));

    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&alert.identifier),
        &content,
        None,
    );
    let identifier = alert.identifier.clone();
    let completion = RcBlock::new(move |error: *mut NSError| {
        if let Some(error) = unsafe { error.as_ref() } {
            debug_log(format!(
                "deliver failed ({identifier}): {}",
                error.localizedDescription()
            ));
        } else {
            debug_log(format!("delivered ({identifier})"));
        }
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
}

fn clear_on(center: &UNUserNotificationCenter, identifiers: &[String]) {
    if identifiers.is_empty() {
        return;
    }
    let ids: Vec<Retained<NSString>> = identifiers
        .iter()
        .map(|id| NSString::from_str(id))
        .collect();
    let array = NSArray::from_retained_slice(&ids);
    center.removePendingNotificationRequestsWithIdentifiers(&array);
    center.removeDeliveredNotificationsWithIdentifiers(&array);
}

struct DelegateIvars {
    activated: async_channel::Sender<String>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = DelegateIvars]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // Suppress system banners if the window returned to the foreground mid-flight.
            completion_handler.call((UNNotificationPresentationOptionNone,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &DynBlock<dyn Fn()>,
        ) {
            autoreleasepool(|_| {
                let request = response.notification().request();
                let raw_identifier = request.identifier().to_string();
                let session_id = session_id_from_identifier(&raw_identifier)
                    .map(str::to_owned)
                    .unwrap_or_else(|| request.content().threadIdentifier().to_string());
                debug_log(format!(
                    "clicked identifier={raw_identifier} resolved_session={session_id}"
                ));
                if !session_id.is_empty() {
                    let _ = self.ivars().activated.try_send(session_id);
                }
            });
            completion_handler.call(());
        }
    }
);

impl NotificationDelegate {
    fn new(activated: async_channel::Sender<String>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { activated });
        unsafe { objc2::msg_send![super(this), init] }
    }
}

pub(crate) fn is_app_bundle() -> bool {
    autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        bundle.bundlePath().to_string().ends_with(".app")
            && bundle
                .bundleIdentifier()
                .is_some_and(|id| !id.to_string().trim().is_empty())
    })
}

pub(crate) fn install(handle: AnyWindowHandle, view: &Entity<Desktop>, cx: &mut App) {
    if !is_app_bundle() {
        return;
    }
    let (tx, rx) = async_channel::bounded::<String>(16);
    let delegate = NotificationDelegate::new(tx);
    autoreleasepool(|_| {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    });
    let should_request = {
        let desktop = view.read(cx);
        desktop.system_notifications && !desktop.demo
    };
    if should_request {
        request_authorization();
    }
    let desktop = view.downgrade();
    cx.spawn(async move |cx| {
        while let Ok(session_id) = rx.recv().await {
            debug_log(format!("activating window for session={session_id}"));
            let _ = handle.update(cx, |_, window, cx| {
                cx.activate(true);
                window.activate_window();
                let _ = desktop.update(cx, |s, cx| {
                    s.focus_session_by_id(&session_id, window, cx);
                });
            });
        }
    })
    .detach();
    // UNUserNotificationCenter keeps a weak reference to its delegate; hold it for the Desktop lifetime.
    cx.observe_release(view, move |_, _| {
        if is_app_bundle() {
            autoreleasepool(|_| {
                let center = UNUserNotificationCenter::currentNotificationCenter();
                center.setDelegate(None);
            });
        }
        drop(delegate);
    })
    .detach();
}

pub(crate) fn request_authorization() {
    if let Some(tx) = worker() {
        let _ = tx.send(WorkerCommand::RequestAuthorization);
    }
}

pub(crate) fn post(alert: &AlertContent) -> bool {
    if let Some(tx) = worker() {
        return tx.send(WorkerCommand::Post(alert.clone())).is_ok();
    }
    if let Some(mtm) = MainThreadMarker::new() {
        autoreleasepool(|_| {
            NSApplication::sharedApplication(mtm)
                .requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
        });
    }
    false
}

pub(crate) fn clear(identifiers: &[String]) {
    if identifiers.is_empty() {
        return;
    }
    if let Some(tx) = worker() {
        let _ = tx.send(WorkerCommand::Clear(identifiers.to_vec()));
    }
}
