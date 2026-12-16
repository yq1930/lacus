//! Notifications with click-to-Session: inside a `.app` bundle the app's own
//! `UNUserNotificationCenter` delegate presents alerts even while Lacus is
//! frontmost and opens the Session a click names; outside a bundle, where
//! `currentNotificationCenter()` throws, the notification plugin carries the
//! same `sessionId` through its actions.

use crate::{commands, computer_permissions, menu_bar, window};
use objc2::{
    AnyThread, ClassType, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationResponse,
    UNNotificationSound, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use std::{
    ptr::NonNull,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

// SAFETY: NSObject may be subclassed. The class adds no instance variables
// and implements only optional delegate methods with the signatures
// UserNotifications declares.
define_class!(
    #[unsafe(super(NSObject))]
    #[name = "LacusNotificationDelegate"]
    struct NotificationDelegate;

    unsafe impl NSObjectProtocol for NotificationDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            let mut options =
                UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List;
            if notification.request().content().sound().is_some() {
                options |= UNNotificationPresentationOptions::Sound;
            }
            completion_handler.call((options,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &block2::DynBlock<dyn Fn()>,
        ) {
            let session = session_id(response);
            if let Some(app) = APP.get().cloned() {
                open_notification(app, session);
            }
            completion_handler.call(());
        }
    }
);

impl NotificationDelegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: NSObject's init may be called on a freshly allocated subclass instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// The notification delegate, kept for the process lifetime so the center's
/// weak `delegate` reference never dangles.
static DELEGATE: OnceLock<Retained<NotificationDelegate>> = OnceLock::new();
static APP: OnceLock<AppHandle> = OnceLock::new();
static AUTHORIZED: AtomicBool = AtomicBool::new(false);

/// Installs the notification delegate inside a `.app` bundle, or the plugin's
/// click handler in development.
pub fn install(app: &AppHandle) {
    let _ = APP.set(app.clone());
    if computer_permissions::bundle_path().is_some() {
        install_bundled();
    } else {
        install_plugin(app);
    }
}

fn install_bundled() {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate = DELEGATE.get_or_init(NotificationDelegate::new);
    center.setDelegate(Some(ProtocolObject::from_ref(&**delegate)));
    authorize_once(&center);
}

fn install_plugin(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.notification().on_action(move |performed| {
        let session = performed
            .notification()
            .and_then(|notification| notification.extra().get("sessionId"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        open_notification(handle.clone(), session);
    });
}

/// Sends a notification; inside a `.app` bundle it names `session_id` in its
/// user info so a click opens that Session, and outside one the plugin stores
/// it as an extra.
pub fn send(
    app: &AppHandle,
    title: String,
    body: String,
    session_id: Option<String>,
    sound: bool,
) -> Result<(), String> {
    if computer_permissions::bundle_path().is_some() {
        send_bundled(title, body, session_id, sound)
    } else {
        let mut builder = app.notification().builder().title(title).body(body);
        if let Some(session_id) = session_id {
            builder = builder.extra("sessionId", session_id);
        }
        builder.show().map_err(|error| error.to_string())
    }
}

fn send_bundled(
    title: String,
    body: String,
    session_id: Option<String>,
    sound: bool,
) -> Result<(), String> {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    authorize_once(&center);
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&title));
    content.setBody(&NSString::from_str(&body));
    if sound {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
    }
    if let Some(session_id) = session_id {
        content.setThreadIdentifier(&NSString::from_str(&session_id));
        let key = NSString::from_str("sessionId");
        let value = NSString::from_str(&session_id);
        let info = NSDictionary::from_slices(&[&*key], &[&*value]);
        // SAFETY: the dictionary holds only property-list objects (NSString
        // keys and values), as `userInfo` requires; its generics are erased at runtime.
        unsafe { content.setUserInfo(info.cast_unchecked::<AnyObject, AnyObject>()) };
    }
    let identifier = NSString::from_str(&uuid::Uuid::new_v4().to_string());
    // SAFETY: the request class method takes an identifier, a content object
    // and an optional trigger (`nil` delivers the notification immediately).
    let request: Retained<UNNotificationRequest> = unsafe {
        msg_send![
            UNNotificationRequest::class(),
            requestWithIdentifier: &*identifier,
            content: &*content,
            trigger: std::ptr::null::<AnyObject>()
        ]
    };
    let handler = block2::RcBlock::new(|error: *mut NSError| {
        if !error.is_null() {
            // SAFETY: AppKit hands a valid NSError for the duration of the callback.
            let message = unsafe { (*error).localizedDescription() };
            eprintln!("Lacus notification: {message}");
        }
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&handler));
    Ok(())
}

/// Removes the delivered notifications tagged with `session_id` on its thread
/// identifier, leaving other Sessions' banners in place.
pub fn clear_session(session_id: String) {
    if computer_permissions::bundle_path().is_none() {
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let callback_center = center.clone();
    let handler = block2::RcBlock::new(move |delivered: NonNull<NSArray<UNNotification>>| {
        // SAFETY: the system delivers a valid array for the duration of the callback.
        let delivered = unsafe { delivered.as_ref() };
        let identifiers: Vec<Retained<NSString>> = delivered
            .to_vec()
            .into_iter()
            .filter_map(|notification| {
                let request = notification.request();
                (request.content().threadIdentifier().to_string() == session_id)
                    .then(|| request.identifier())
            })
            .collect();
        if !identifiers.is_empty() {
            callback_center.removeDeliveredNotificationsWithIdentifiers(
                &NSArray::from_retained_slice(&identifiers),
            );
        }
    });
    center.getDeliveredNotificationsWithCompletionHandler(&handler);
}

fn authorize_once(center: &UNUserNotificationCenter) {
    if AUTHORIZED.swap(true, Ordering::AcqRel) {
        return;
    }
    let handler = block2::RcBlock::new(|_granted: objc2::runtime::Bool, _error: *mut NSError| {});
    center.requestAuthorizationWithOptions_completionHandler(
        UNAuthorizationOptions::Alert
            | UNAuthorizationOptions::Sound
            | UNAuthorizationOptions::Badge,
        &handler,
    );
}

fn session_id(response: &UNNotificationResponse) -> Option<String> {
    let info = response.notification().request().content().userInfo();
    let key = NSString::from_str("sessionId");
    let value = info.objectForKey(&key)?;
    let value = value.downcast::<NSString>().ok()?;
    Some(value.to_string())
}

fn open_notification(app: AppHandle, session: Option<String>) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        commands::clear_attention(&handle);
        window::activate_app();
        match session.as_deref() {
            Some(id) if commands::is_session_id(id) => {
                clear_session(id.to_owned());
                menu_bar::open_session(&handle, id);
            }
            _ => window::show(&handle),
        }
    });
}
