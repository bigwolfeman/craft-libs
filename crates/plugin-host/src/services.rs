//! What the host app gives a plugin host. The plugin host owns the rules (permissions, quotas,
//! budgets). The app owns the document, the command layer, the log, and the user interface.
//!
//! Every method is a real seam. There are no default bodies, so an app cannot ship an
//! implementation that quietly ignores a call.

use std::any::Any;
use std::sync::atomic::AtomicBool;

use craft_command::Owner;
use craft_plugin_abi::permissions::DocScope;
use serde_json::{Value, json};

use crate::engine::MaybeSendSync;

/// App name and version for `host.info`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostInfo {
    pub app: String,
    pub version: String,
    /// The language the app shows, as a BCP 47 tag (`en`, `cs`), so a plugin can show its own text in it.
    pub language: String,
}

/// `host.log` severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn parse(name: &str) -> Option<LogLevel> {
        match name {
            "debug" => Some(LogLevel::Debug),
            "info" => Some(LogLevel::Info),
            "warn" => Some(LogLevel::Warn),
            "error" => Some(LogLevel::Error),
            _ => None,
        }
    }
}

/// One row for `cmd.list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandInfo {
    pub id: String,
    pub label: String,
}

/// Why `cmd.execute` did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandFailure {
    /// The id is not in the registry. The guest sees `E_BAD_ARG`.
    Unknown,
    /// The command ran and failed, or a gate vetoed it. The guest sees `{"error": message}`.
    Failed(String),
}

/// Why `doc.query` did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryFailure {
    /// The query is malformed. The guest sees `E_BAD_ARG`.
    BadQuery(String),
    /// The app has no document or does not serve this scope. The guest sees `E_UNSUPPORTED`.
    Unsupported,
}

/// One running app a plugin may reach through Craft Link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkApp {
    /// App name, as in the instance record (`filmcraft`, `effectcraft`).
    pub app: String,
    pub app_version: String,
}

/// Why `link.call` or `link.apps` did not produce a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkFailure {
    /// No instance of the app is running. The guest sees `{"error": message}`.
    NotRunning(String),
    /// Discovery, the socket, the handshake, or the peer failed. The guest sees `{"error": message}`.
    Failed(String),
    /// The user cancelled while the call was in flight. The guest sees `E_CANCELLED`.
    Cancelled,
}

/// How the app should hand a service reply back to the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAnswer {
    /// The body is JSON and goes to the plugin as a value.
    Json,
    /// The body is an image. The plugin gets a handle it can name in an `image` widget, never the bytes.
    Image,
}

/// One request a plugin sends through `service.request`. The plugin host has checked the
/// `service.call:<service>` grant and the shape of every field before the app sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceRequest {
    /// The service name from the grant (`foto-index`).
    pub service: String,
    /// `GET`, `POST`, `PUT`, `PATCH` or `DELETE`.
    pub method: String,
    /// Path and query on the service, starting with `/`. Never a full address.
    pub path: String,
    /// JSON body, for methods that send one.
    pub body: Option<Value>,
    pub answer: ServiceAnswer,
    /// The contribution of this plugin that gets the reply event, if the plugin named one.
    pub reply_to: Option<String>,
}

/// The id of a request in flight. The app picks it and repeats it in the reply event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ServiceTicket(pub u64);

/// How a request ended, as the app reports it back to the plugin.
#[derive(Clone, Debug, PartialEq)]
pub enum ServiceOutcome {
    /// The service answered with JSON (`ServiceAnswer::Json`). `status` is the HTTP status.
    Json { status: u16, body: Value },
    /// The service answered with an image (`ServiceAnswer::Image`). The app keeps the pixels under
    /// the ticket; an `image` widget names it as `{"request": <ticket>}`.
    Image { status: u16, width: u32, height: u32 },
    /// The request never got an answer: no connection, a timeout, a body that was not JSON or not
    /// an image. The message is for the user.
    Failed(String),
}

impl ServiceOutcome {
    /// The panel event the app sends to the `reply_to` contribution:
    /// `{"event": "reply", "request": <ticket>, ...}`.
    pub fn reply_event(&self, ticket: ServiceTicket) -> Value {
        match self {
            ServiceOutcome::Json { status, body } => json!({ "event": "reply", "request": ticket.0, "status": status, "body": body }),
            ServiceOutcome::Image { status, width, height } => {
                json!({ "event": "reply", "request": ticket.0, "status": status, "image": { "width": width, "height": height } })
            }
            ServiceOutcome::Failed(message) => json!({ "event": "reply", "request": ticket.0, "error": message }),
        }
    }
}

/// A service the plugin may call, as `service.list` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceInfo {
    pub service: String,
    /// `ready`, `unchecked` (address or token changed and not verified yet) or `unavailable`.
    pub state: String,
    /// Why the service is not ready, for the plugin to show.
    pub reason: Option<String>,
}

/// Why `service.request` was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceFailure {
    /// The app has no service of that name. The guest sees `{"error": message}`.
    Unknown(String),
    /// The service is set up but cannot be reached or is not configured. The guest sees `{"error": message}`.
    Unavailable(String),
    /// Too many requests in flight for this plugin. The guest sees `E_LIMIT`.
    Busy,
}

/// The app could not get entropy from the system. The message is for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntropyUnavailable(pub String);

/// A message the user must see, such as a plugin fault or a tripped circuit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserNotice {
    pub plugin_id: String,
    pub contribution: Option<String>,
    pub message: String,
}

impl UserNotice {
    /// A notice whose `message` is plugin influenced text. The message becomes one safe line of at
    /// most [`craft_plugin_abi::text::MAX_NOTICE_CHARS`] characters, so a plugin cannot
    /// queue a huge toast, forge a second line, or hide text with bidi controls. Build every notice
    /// with this, never with a struct literal.
    pub fn new(plugin_id: impl Into<String>, contribution: Option<String>, message: &str) -> UserNotice {
        UserNotice { plugin_id: plugin_id.into(), contribution, message: craft_plugin_abi::text::clean_notice(message) }
    }
}

/// Opaque id the app returns from `begin_call` and gets back in `end_call`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallScope(pub u64);

/// How a guest call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallOutcome {
    /// The guest returned a response.
    Completed,
    /// The guest trapped, broke a budget, or returned a malformed response. The app must restore
    /// the document to the state `begin_call` saw.
    Faulted(String),
    /// The user cancelled. The app decides whether to keep partial work.
    Cancelled,
}

/// The app side of every host call and of the call lifecycle.
pub trait Services: MaybeSendSync {
    fn host_info(&self) -> HostInfo;
    /// Receive a `host.log` line. The plugin host already rate limited it.
    fn log(&self, owner: &Owner, level: LogLevel, message: &str);
    /// Receive `host.progress`. `fraction` is in `0.0..=1.0`.
    fn progress(&self, owner: &Owner, fraction: f64, message: Option<&str>);
    /// Every command the app has. The plugin host filters the list by the plugin's grants.
    fn list_commands(&self) -> Vec<CommandInfo>;
    /// Run one command as one undo step with `Origin::Plugin`. The plugin host has already checked
    /// `commands.run`. The call arrives inside [`Services::lend_session`], so the app can reach its
    /// session. That holds in a command body and in a `before` gate.
    fn execute_command(&self, owner: &Owner, id: &str, params: &Value) -> Result<Value, CommandFailure>;
    /// Answer a snapshot query. The plugin host has already checked `doc.read` for `scope`.
    fn doc_query(&self, owner: &Owner, scope: DocScope, query: &Value) -> Result<Value, QueryFailure>;
    /// Wall clock, milliseconds since the Unix epoch. For `time.now` with the `clock` permission
    /// and for grant time stamps.
    fn unix_millis(&self) -> u64;
    /// Fill `buf` with entropy. For `random.bytes` with the `random` permission. If the system has no
    /// entropy, return `Err`. The plugin host then fails the call with `E_UNSUPPORTED`. Never fill `buf`
    /// with a fixed pattern and return `Ok`: the guest would take it for random bytes.
    fn fill_random(&self, buf: &mut [u8]) -> Result<(), EntropyUnavailable>;
    /// Tell the user something.
    fn notify(&self, notice: UserNotice);
    /// Every app with a live Craft Link instance. The plugin host filters the list by the plugin's
    /// `link.call:<app>` grants. `crate::link::LinkClient` (feature `link`) is a ready
    /// implementation.
    ///
    /// An app with no Craft Link returns `Ok(Vec::new())`: no app is running, so a plugin sees an
    /// empty list.
    fn link_apps(&self, owner: &Owner) -> Result<Vec<LinkApp>, LinkFailure>;
    /// Call `method` on the running `app` and wait for the reply. The plugin host has already
    /// checked `link.call:<app>`. The call blocks the calling thread, so run link calling
    /// contributions with `budget: batch` off the UI thread. Poll `cancel` and return
    /// [`LinkFailure::Cancelled`] when it is set.
    ///
    /// An app with no Craft Link returns [`LinkFailure::NotRunning`] with a message. The guest
    /// sees `{"error": message}`.
    fn link_call(&self, owner: &Owner, app: &str, method: &str, params: &Value, cancel: &AtomicBool) -> Result<Value, LinkFailure>;
    /// Start `request` and return at once. The app keeps the address and the credentials of each
    /// service; the plugin never sees them. It runs the request off the calling thread and, when
    /// `request.reply_to` names a panel, later sends it [`ServiceOutcome::reply_event`]. An app with
    /// no services returns [`ServiceFailure::Unknown`].
    fn service_request(&self, owner: &Owner, request: ServiceRequest) -> Result<ServiceTicket, ServiceFailure>;
    /// The services the app knows, with their state. The plugin host filters the list by the
    /// plugin's `service.call:<name>` grants.
    fn service_list(&self, owner: &Owner) -> Vec<ServiceInfo>;
    /// Make `session` reachable for host calls while `run` executes.
    ///
    /// The plugin host calls this around every guest call that runs inside a command body or a
    /// `before` gate. Both hold the app session as `&mut`, and the guest's host calls come back
    /// through `&self` methods of this trait. An app whose host calls need the session moves it
    /// somewhere they can reach, runs `run`, and puts it back, also when `run` unwinds.
    ///
    /// `session` is the app's own session type. An app that cannot use the value (a type it does
    /// not know) still runs `run`; its host calls then fail with a busy error.
    fn lend_session(&self, session: &mut dyn Any, run: &mut dyn FnMut());
    /// A guest call starts. The app opens an undo checkpoint.
    fn begin_call(&self, owner: &Owner, contribution: &str) -> CallScope;
    /// The guest call ends. On `Faulted` the app restores the checkpoint.
    fn end_call(&self, scope: CallScope, outcome: &CallOutcome);
}

/// Run `body` inside [`Services::lend_session`] and return what it returns. `None` means the app
/// did not run the body, which breaks the trait contract. The guest did not run then.
pub fn lend<R>(services: &dyn Services, session: &mut dyn Any, body: impl FnOnce() -> R) -> Option<R> {
    let mut body = Some(body);
    let mut out = None;
    services.lend_session(session, &mut || {
        if let Some(body) = body.take() {
            out = Some(body());
        }
    });
    out
}
