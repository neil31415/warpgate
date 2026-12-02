pub mod api;
pub mod auth;
mod config;
pub mod consts;
pub mod encryption;
mod error;
pub mod eventhub;
pub mod fuzzy;
pub mod helpers;
pub mod http_headers;
pub mod secrets;
mod state;
pub mod ticket_window;
mod try_macro;
mod types;
pub mod version;

pub use config::*;
pub use error::{UserFacingReason, WarpgateError, io_connect_reason};
pub use helpers::password_policy::{PasswordPolicy, PasswordPolicyViolation, validate_password};
pub use secrets::{
    BackendType, MaybeSecretRef, SecretBackendConfig, SecretError, SecretRef, SecretResolver,
    StoredSecrets, VaultAppRoleAuth, VaultAuthConfig, VaultKubernetesAuth, VaultTokenAuth,
};
pub use state::GlobalParams;
pub use ticket_window::{
    DEFAULT_ACTIVATION_GRACE_SECONDS, DEFAULT_MAX_SCHEDULE_LENGTH_SECONDS,
    MIN_TICKET_DURATION_SECONDS, OUTSIDE_ACCESS_WINDOW, ResolvedWindow, ScheduleWeekday,
    TicketWindow, WeeklySchedule, WindowLimits, WindowRequest, approval_lapsed, resolve_window,
};
pub use types::*;
