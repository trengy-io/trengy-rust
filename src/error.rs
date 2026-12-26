use std::fmt;

use serde_json::{Map, Value};

/// Refusal codes documented in API v1. New codes may appear: never treat this list as complete.
pub const ERROR_CODES: &[&str] = &[
    "insufficient_balance",
    "invalid_address",
    "receiver_not_activated",
    "invalid_resource_value",
    "invalid_rent_duration",
    "invalid_client_order_id",
    "invalid_request",
    "system_inactive",
    "address_change_too_soon",
    "forbidden",
    "recipient_not_allowed",
    "key_daily_limit",
    "idempotency_conflict",
    "price_changed",
    "rate_limited",
    "check_unavailable",
];

/// Every error of this library.
///
/// [`Error::InvalidArgument`] is returned before anything is sent; every other variant is about the API or
/// the network.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// A wrong argument or option. Nothing was sent.
    InvalidArgument(String),
    /// A keyed method was called without an API key. Nothing was sent.
    NoApiKey(String),
    /// The API answered with an error status (or a read method got something that is not JSON of the
    /// documented form). For a purchase it means that every attempt of this call was refused, so this call
    /// charged nothing. See [`ApiError::kind`].
    Api(Box<ApiError>),
    /// A read method got no answer: the connection failed or timed out on every attempt.
    /// Purchases never return it: see [`Error::PurchaseOutcomeUnknown`].
    Connection(ConnectionError),
    /// A purchase may or may not have been charged.
    PurchaseOutcomeUnknown(Box<PurchaseOutcomeUnknownError>),
    /// The order was accepted but did not reach a final status in time. Not "not bought".
    WaitTimeout(Box<WaitTimeoutError>),
    /// The order was accepted, then checking its status failed. Not "not bought".
    OrderCheckFailed(Box<OrderCheckFailedError>),
}

impl Error {
    pub(crate) fn api(error: ApiError) -> Error {
        Error::Api(Box::new(error))
    }

    pub(crate) fn outcome_unknown(error: PurchaseOutcomeUnknownError) -> Error {
        Error::PurchaseOutcomeUnknown(Box::new(error))
    }

    pub(crate) fn wait_timeout(error: WaitTimeoutError) -> Error {
        Error::WaitTimeout(Box::new(error))
    }

    pub(crate) fn check_failed(error: OrderCheckFailedError) -> Error {
        Error::OrderCheckFailed(Box::new(error))
    }

    /// Whether this is an error about the API or the network (not a wrong argument).
    pub fn is_trengy_error(&self) -> bool {
        !matches!(self, Error::InvalidArgument(_))
    }

    /// The HTTP error, when this is a proven refusal or another error answer of a read.
    pub fn as_api(&self) -> Option<&ApiError> {
        match self {
            Error::Api(error) => Some(error),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidArgument(message) | Error::NoApiKey(message) => f.write_str(message),
            Error::Api(error) => f.write_str(&error.message),
            Error::Connection(error) => f.write_str(&error.message),
            Error::PurchaseOutcomeUnknown(error) => f.write_str(&error.message),
            Error::WaitTimeout(error) => f.write_str(&error.message),
            Error::OrderCheckFailed(error) => f.write_str(&error.message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::OrderCheckFailed(error) => error
                .cause
                .as_deref()
                .map(|e| e as &(dyn std::error::Error + 'static)),
            _ => None,
        }
    }
}

/// The class of an [`ApiError`], by HTTP status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ApiErrorKind {
    /// 400: refused, nothing charged.
    BadRequest,
    /// 401: no key, a wrong or revoked key.
    Authentication,
    /// 403: `forbidden` (read-only key) or `recipient_not_allowed`.
    PermissionDenied,
    /// 404: no such order (or a TRX transfer that is not seen yet).
    NotFound,
    /// 409: `idempotency_conflict` or `price_changed`, nothing charged.
    Conflict,
    /// 429: `rate_limited`; see `retry_after`.
    RateLimit,
    /// 5xx: `system_inactive`, `check_unavailable` or a server problem.
    ServiceUnavailable,
    /// Any other status, including a refused redirect and a 200 that is not JSON.
    Other,
}

/// An error answer of the API. Branch on `status`, [`ApiError::kind`] and `code`; the message is for people.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub message: String,
    /// HTTP status.
    pub status: u16,
    /// Refusal code such as `insufficient_balance`; `None` when the body has none.
    pub code: Option<String>,
    /// The `X-Request-Id` header: give it to support.
    pub request_id: Option<String>,
    /// Seconds from `Retry-After`, when the answer had it.
    pub retry_after: Option<u64>,
    /// The parsed JSON body of the refusal, when it was a JSON object.
    pub details: Option<Map<String, Value>>,
}

impl ApiError {
    /// The class of the error, by HTTP status.
    pub fn kind(&self) -> ApiErrorKind {
        match self.status {
            300..=399 => ApiErrorKind::Other,
            400 => ApiErrorKind::BadRequest,
            401 => ApiErrorKind::Authentication,
            403 => ApiErrorKind::PermissionDenied,
            404 => ApiErrorKind::NotFound,
            409 => ApiErrorKind::Conflict,
            429 => ApiErrorKind::RateLimit,
            500.. => ApiErrorKind::ServiceUnavailable,
            _ => ApiErrorKind::Other,
        }
    }
}

/// A read method got no answer.
#[derive(Debug, Clone)]
pub struct ConnectionError {
    pub message: String,
}

/// A purchase may or may not have been charged.
///
/// At least one attempt may have reached Trengy (a lost connection, a timeout, 500/502/504, a 503 without
/// a documented code, an unreadable confirmation), and no later answer proved the outcome. A refusal after
/// such an attempt does not prove "nothing charged" either. Repeat the same purchase with the same
/// `client_order_id` and the same parameters (it never charges twice), or find the order with
/// `list_orders`. Never buy again with a new `client_order_id`.
#[derive(Debug, Clone)]
pub struct PurchaseOutcomeUnknownError {
    pub message: String,
    /// The `client_order_id` of the purchase: repeat with it.
    pub client_order_id: String,
    /// HTTP status of the last answer; `None` when the last attempt got no answer.
    pub status: Option<u16>,
    /// Refusal code of the last answer.
    pub code: Option<String>,
    /// `X-Request-Id` of the last answer.
    pub request_id: Option<String>,
}

/// The order was accepted but did not reach a final status in time.
/// This is NOT "not bought": the order exists and may still be delivered.
#[derive(Debug, Clone)]
pub struct WaitTimeoutError {
    pub message: String,
    pub order_id: i64,
    pub client_order_id: Option<String>,
    pub last_status: Option<String>,
}

/// The order was accepted, then checking its status failed with an error that waiting does not fix
/// (for example 401 after the key was revoked). This is NOT "not bought": the order exists.
#[derive(Debug)]
pub struct OrderCheckFailedError {
    pub message: String,
    pub order_id: i64,
    pub client_order_id: Option<String>,
    pub last_status: Option<String>,
    /// The error of the status check, when there was one.
    pub cause: Option<Box<Error>>,
}
