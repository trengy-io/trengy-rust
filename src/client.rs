use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Number, Value};
use ureq::http::{self, HeaderMap, Uri};

use crate::error::{
    ApiError, ConnectionError, Error, OrderCheckFailedError, PurchaseOutcomeUnknownError,
    WaitTimeoutError,
};
use crate::types::{
    AccountBalance, AccountInfo, ApiOrder, BatchItem, BuyAndWaitResult, CreateOrderResponse,
    DepositOrder, EnergyInfo, OrdersPage, OrdersResponse, QuoteResponse, RechargeAddress,
};

/// Version of this library.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The address of the API.
pub const DEFAULT_BASE_URL: &str = "https://trengy.io/api/v1";
/// Final statuses of an order bought from the balance.
pub const API_ORDER_FINAL_STATUSES: &[&str] = &["ResourcesDelegated", "Refunded"];
/// Final statuses of an order bought by a TRX transfer.
pub const DEPOSIT_ORDER_FINAL_STATUSES: &[&str] = &[
    "ResourcesDelegated",
    "Refunded",
    "AmountNotMatched",
    "RecipientNotActivated",
    "Failed",
];

/// Refusals of a purchase (POST /energy/order and /energy/orders) the contract documents, so the attempt
/// charged nothing: `None` - by the HTTP status alone; a list - only an `application/json` body with one of
/// these codes for this status. 400 is also a validation problem: `application/problem+json` with no code,
/// whose `errors` is a non-empty object of string arrays. Anything else may have been charged.
/// The same table is in trengy-python, trengy-js and trengy-php.
pub const PURCHASE_REFUSALS: &[(u16, Option<&[&str]>)] = &[
    (
        400,
        Some(&[
            "insufficient_balance",
            "invalid_address",
            "receiver_not_activated",
            "invalid_resource_value",
            "invalid_rent_duration",
            "invalid_client_order_id",
            "key_daily_limit",
            "invalid_request",
        ]),
    ),
    (401, None),
    (403, Some(&["forbidden", "recipient_not_allowed"])),
    (409, Some(&["idempotency_conflict", "price_changed"])),
    (429, Some(&["rate_limited"])),
    (503, Some(&["system_inactive", "check_unavailable"])),
];

const MIN_RESOURCE_VALUE: i64 = 32_000;
const MIN_KEY_LENGTH: usize = 16;
/// The largest whole number every SDK reads exactly (2^53 - 1, as in JavaScript).
const MAX_SAFE_INT: f64 = 9_007_199_254_740_991.0;

/// The kind of an order for [`is_final_status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKind {
    /// An order bought from the balance.
    Api,
    /// An order bought by a TRX transfer.
    Deposit,
}

/// Whether a status is final. Unknown statuses are never final.
pub fn is_final_status(status: &str, kind: OrderKind) -> bool {
    match kind {
        OrderKind::Api => API_ORDER_FINAL_STATUSES.contains(&status),
        OrderKind::Deposit => DEPOSIT_ORDER_FINAL_STATUSES.contains(&status),
    }
}

/// An event for the logger: every answer, repeat and connection failure. It never contains the key.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEvent {
    /// `response`, `retry` or `connection_error`.
    pub event: &'static str,
    pub method: &'static str,
    pub path: String,
    pub attempt: u32,
    /// HTTP status; `None` when there was no answer.
    pub status: Option<u16>,
    pub code: Option<String>,
    pub request_id: Option<String>,
    /// The pause before a repeat (`retry` events).
    pub delay: Option<Duration>,
    /// Describes a connection failure.
    pub message: Option<String>,
}

type Logger = Arc<dyn Fn(&LogEvent) + Send + Sync>;

/// A purchase for one address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct CreateOrderRequest {
    /// TRON address that gets the Energy.
    pub receive_address: String,
    /// Energy units, at least 32000.
    pub resource_value: i64,
    /// Your own unique order number: required, 1 to 64 characters (UTF-16 code units). A repeat with the
    /// same `client_order_id` returns the same order and does not charge again.
    pub client_order_id: String,
    /// SUN per unit: refuse if the price changed. `None` is not sent.
    pub expected_price: Option<i64>,
}

/// A purchase for up to 20 addresses, all or none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct CreateOrdersRequest {
    pub items: Vec<BatchItem>,
    pub client_order_id: String,
    pub expected_price: Option<i64>,
}

/// Options of `wait_for_order` and `buy_and_wait`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitOptions {
    /// Bounds the whole waiting: every status request and every pause. Default 300 s.
    pub timeout: Duration,
    /// The pause between status requests. Default 3 s.
    pub poll_interval: Duration,
    /// Put into the errors of `wait_for_order`; `buy_and_wait` uses the one of its request.
    pub client_order_id: Option<String>,
}

impl Default for WaitOptions {
    fn default() -> Self {
        WaitOptions {
            timeout: Duration::from_secs(300),
            poll_interval: Duration::from_secs(3),
            client_order_id: None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OrderBody<'a> {
    receive_address: &'a str,
    resource_value: i64,
    rent_duration_in_hours: i64,
    client_order_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_price: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchBody<'a> {
    items: &'a [BatchItem],
    rent_duration_in_hours: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_order_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_price: Option<i64>,
}

/// Builder of a [`Trengy`] client.
pub struct TrengyBuilder {
    api_key: Option<String>,
    base_url: String,
    timeout: Duration,
    max_retries: u32,
    max_retry_delay: Duration,
    logger: Option<Logger>,
}

impl fmt::Debug for TrengyBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrengyBuilder")
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .finish()
    }
}

impl TrengyBuilder {
    /// The API key. Without it the `TRENGY_API_KEY` environment variable is used, but only with the default
    /// `https://trengy.io` address: for another base URL pass the key here. Open methods work without a key.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// The API address. Defaults to `https://trengy.io/api/v1`. Only https, except for localhost.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// The longest time of one HTTP request, answer included. Default 20 s.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Automatic repeats after a connection failure, 429 or 503: 0 to 10, default 2.
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// The longest pause before a repeat; a longer `Retry-After` is returned as an error. Default 60 s.
    pub fn max_retry_delay(mut self, delay: Duration) -> Self {
        self.max_retry_delay = delay;
        self
    }

    /// Called for every answer, repeat and connection failure. Events never contain the key.
    pub fn log(mut self, logger: impl Fn(&LogEvent) + Send + Sync + 'static) -> Self {
        self.logger = Some(Arc::new(logger));
        self
    }

    /// Creates the client. Wrong options return [`Error::InvalidArgument`].
    pub fn build(self) -> Result<Trengy, Error> {
        let base_url = self.base_url.trim_end_matches('/').to_string();
        let uri: Uri = base_url
            .parse()
            .map_err(|_| invalid("base_url is not a valid URL"))?;
        let host = uri.host().unwrap_or("").to_string();
        let loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]" | "::1");
        let scheme = uri.scheme_str().unwrap_or("");
        if !(scheme == "https" || (scheme == "http" && loopback)) {
            return Err(invalid(
                "base_url must use https (plain http is allowed only for localhost)",
            ));
        }
        let authority = uri.authority().map(|a| a.as_str()).unwrap_or("");
        if host.is_empty()
            || authority.contains('@')
            || uri.query().is_some()
            || base_url.contains('#')
        {
            return Err(invalid(
                "base_url must not contain credentials, a query or a fragment",
            ));
        }
        let default_origin =
            scheme == "https" && host == "trengy.io" && matches!(uri.port_u16(), None | Some(443));

        // The key from the environment belongs to trengy.io: it is never sent to another address.
        let mut key_ignored = false;
        let key = match self.api_key {
            Some(key) => key,
            None => {
                let from_env = std::env::var("TRENGY_API_KEY").unwrap_or_default();
                if !from_env.is_empty() && !default_origin {
                    key_ignored = true;
                    String::new()
                } else {
                    from_env
                }
            }
        };
        if !key.is_empty() && !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Err(invalid("api_key must be a single line of visible ASCII characters (the key is not shown here)"));
        }
        if !key.is_empty() && key.len() < MIN_KEY_LENGTH {
            return Err(invalid(&format!(
                "api_key is too short: a Trengy key has at least {MIN_KEY_LENGTH} characters (the key is not shown here)"
            )));
        }
        if self.timeout.is_zero() {
            return Err(invalid("timeout must be more than 0"));
        }
        if self.max_retries > 10 {
            return Err(invalid("max_retries must be a whole number from 0 to 10"));
        }

        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // Never follow a redirect: the key must not go to another address.
            .max_redirects(0)
            .max_idle_connections(0)
            .max_idle_connections_per_host(0)
            .user_agent(format!("trengy-rust/{VERSION}"))
            .accept("application/json");
        if loopback {
            config = config.proxy(None);
        }
        Ok(Trengy {
            key: if key.is_empty() { None } else { Some(key) },
            key_ignored,
            base_url,
            timeout: self.timeout,
            max_retries: self.max_retries,
            max_retry_delay: self.max_retry_delay,
            logger: self.logger,
            agent: config.build().into(),
        })
    }
}

/// Client of the Trengy API. It is `Send + Sync`; `Debug` never shows the key.
pub struct Trengy {
    key: Option<String>,
    key_ignored: bool,
    base_url: String,
    timeout: Duration,
    max_retries: u32,
    max_retry_delay: Duration,
    logger: Option<Logger>,
    agent: ureq::Agent,
}

impl fmt::Debug for Trengy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Trengy")
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.has_api_key())
            .finish()
    }
}

fn invalid(message: &str) -> Error {
    Error::InvalidArgument(message.to_string())
}

impl Trengy {
    /// A client with the default options: `https://trengy.io`, the key from `TRENGY_API_KEY` if it is set.
    pub fn new() -> Result<Trengy, Error> {
        Trengy::builder().build()
    }

    /// A builder of a client with options.
    pub fn builder() -> TrengyBuilder {
        TrengyBuilder {
            api_key: None,
            base_url: DEFAULT_BASE_URL.to_string(),
            timeout: Duration::from_secs(20),
            max_retries: 2,
            max_retry_delay: Duration::from_secs(60),
            logger: None,
        }
    }

    /// Whether the client has an API key. The key itself is never exposed.
    pub fn has_api_key(&self) -> bool {
        self.key.is_some()
    }

    /// The API address.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    // ---- Open methods ----

    /// GET /energy/info: price, minimum, available Energy, address for buying by a TRX transfer.
    /// `extended` asks for the Trengy fields (`?extended=1`), found in `extra`.
    pub fn get_energy_info(&self, extended: bool) -> Result<EnergyInfo, Error> {
        let query = if extended {
            "?extended=1".to_string()
        } else {
            String::new()
        };
        self.read("GET", "/energy/info", &query, false, None)
    }

    /// GET /energy/order/{depositHash}: status of a purchase made by a TRX transfer.
    pub fn get_deposit_order(&self, deposit_hash: &str) -> Result<DepositOrder, Error> {
        if deposit_hash.len() != 64 || !deposit_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("deposit_hash must be 64 hexadecimal characters"));
        }
        self.read(
            "GET",
            &format!("/energy/order/{}", deposit_hash.to_ascii_lowercase()),
            "",
            false,
            None,
        )
    }

    // ---- Keyed methods ----

    /// POST /energy/order: buys Energy from the balance. Spends money.
    ///
    /// Repeats after a connection failure, 429 or 503 send the same body with the same `client_order_id`, so
    /// the order is never charged twice. Returns [`Error::PurchaseOutcomeUnknown`] when the outcome is not known.
    pub fn create_order(&self, request: &CreateOrderRequest) -> Result<CreateOrderResponse, Error> {
        self.check_client_order_id(&request.client_order_id)?;
        if request.receive_address.is_empty() {
            return Err(invalid("receive_address is required: a TRON address"));
        }
        require_int(
            "resource_value",
            request.resource_value,
            MIN_RESOURCE_VALUE,
            None,
        )?;
        if let Some(price) = request.expected_price {
            require_int("expected_price", price, 1, None)?;
        }
        let body = OrderBody {
            receive_address: &request.receive_address,
            resource_value: request.resource_value,
            rent_duration_in_hours: 1,
            client_order_id: &request.client_order_id,
            expected_price: request.expected_price,
        };
        let confirmed = self.request(
            "POST",
            "/energy/order",
            "",
            Purpose::Purchase {
                client_order_id: &request.client_order_id,
                confirms: &confirms_order,
            },
            Some(json_bytes(&body)?),
            None,
            None,
        )?;
        self.confirmation(&request.client_order_id, confirmed)
    }

    /// POST /energy/orders: up to 20 recipients in one purchase, all or none. Spends money.
    pub fn create_orders(&self, request: &CreateOrdersRequest) -> Result<OrdersResponse, Error> {
        self.check_client_order_id(&request.client_order_id)?;
        require_items(&request.items)?;
        if let Some(price) = request.expected_price {
            require_int("expected_price", price, 1, None)?;
        }
        let body = BatchBody {
            items: &request.items,
            rent_duration_in_hours: 1,
            client_order_id: Some(&request.client_order_id),
            expected_price: request.expected_price,
        };
        let count = request.items.len();
        let confirms = move |data: &Value| confirms_batch(data, count);
        let confirmed = self.request(
            "POST",
            "/energy/orders",
            "",
            Purpose::Purchase {
                client_order_id: &request.client_order_id,
                confirms: &confirms,
            },
            Some(json_bytes(&body)?),
            None,
            None,
        )?;
        self.confirmation(&request.client_order_id, confirmed)
    }

    /// POST /energy/quote: price of a purchase without buying.
    pub fn quote(&self, items: &[BatchItem]) -> Result<QuoteResponse, Error> {
        require_items(items)?;
        let body = BatchBody {
            items,
            rent_duration_in_hours: 1,
            client_order_id: None,
            expected_price: None,
        };
        self.read("POST", "/energy/quote", "", true, Some(json_bytes(&body)?))
    }

    /// GET /energy/order/api/{id}: status of an order bought from the balance.
    pub fn get_order(&self, order_id: i64) -> Result<ApiOrder, Error> {
        require_int("order_id", order_id, 1, None)?;
        self.read(
            "GET",
            &format!("/energy/order/api/{order_id}"),
            "",
            true,
            None,
        )
    }

    /// GET /energy/orders: history of API orders, newest first. `limit` is 1 to 100.
    pub fn list_orders(&self, page: Option<i64>, limit: Option<i64>) -> Result<OrdersPage, Error> {
        let mut query = Vec::new();
        if let Some(page) = page {
            require_int("page", page, 1, None)?;
            query.push(format!("page={page}"));
        }
        if let Some(limit) = limit {
            require_int("limit", limit, 1, Some(100))?;
            query.push(format!("limit={limit}"));
        }
        let query = if query.is_empty() {
            String::new()
        } else {
            format!("?{}", query.join("&"))
        };
        self.read("GET", "/energy/orders", &query, true, None)
    }

    /// GET /account/info: balance, price and top-up address.
    pub fn get_account_info(&self) -> Result<AccountInfo, Error> {
        self.read("GET", "/account/info", "", true, None)
    }

    /// GET /account/balance: balance, TRX.
    pub fn get_balance(&self) -> Result<AccountBalance, Error> {
        self.read("GET", "/account/balance", "", true, None)
    }

    /// GET /account/recharge-address: your permanent top-up address.
    pub fn get_recharge_address(&self) -> Result<RechargeAddress, Error> {
        self.read("GET", "/account/recharge-address", "", true, None)
    }

    /// Polls GET /energy/order/api/{id} until `ResourcesDelegated` or `Refunded`.
    ///
    /// `timeout` bounds the whole waiting: every status request and every pause; an answer that comes after
    /// the deadline is not used. When it runs out: [`Error::WaitTimeout`] (with the order number), which is
    /// not "not bought". When a status request fails with an error that waiting does not fix, or answers
    /// about another order: [`Error::OrderCheckFailed`] (with the order number).
    pub fn wait_for_order(&self, order_id: i64, options: &WaitOptions) -> Result<ApiOrder, Error> {
        require_int("order_id", order_id, 1, None)?;
        if let (Some(key), Some(cid)) = (&self.key, &options.client_order_id) {
            if cid.contains(key.as_str()) {
                return Err(invalid("client_order_id must not contain the API key"));
            }
        }
        self.wait(
            order_id,
            options.timeout,
            options.poll_interval,
            options.client_order_id.clone(),
        )
    }

    /// Buys from the balance and waits for the final status.
    ///
    /// Returns the order in `ResourcesDelegated` (delivered) or `Refunded` (not delivered, money back on the
    /// balance): check `result.status()`. When the purchase answer already has a final status (a repeat of a
    /// finished order), it is returned without a status request. `timeout` counts from the moment the purchase
    /// is accepted; the purchase request itself is bounded by the client timeout and `max_retries`.
    pub fn buy_and_wait(
        &self,
        request: &CreateOrderRequest,
        options: &WaitOptions,
    ) -> Result<BuyAndWaitResult, Error> {
        let accepted = self.create_order(request)?;
        if is_final_status(&accepted.status, OrderKind::Api) {
            return Ok(BuyAndWaitResult::Accepted(accepted));
        }
        let order = self.wait(
            accepted.id,
            options.timeout,
            options.poll_interval,
            Some(request.client_order_id.clone()),
        )?;
        Ok(BuyAndWaitResult::Order(order))
    }

    fn wait(
        &self,
        order_id: i64,
        timeout: Duration,
        poll_interval: Duration,
        client_order_id: Option<String>,
    ) -> Result<ApiOrder, Error> {
        let deadline = Instant::now() + timeout;
        let mut last_status: Option<String> = None;
        let timed_out = |last_status: &Option<String>| {
            Error::wait_timeout(WaitTimeoutError {
                message: format!(
                    "Order {order_id} was accepted but has no final status after {} s (last status: {}). It is not \
                     \"not bought\": check it later with get_order({order_id}) and do not buy again with a new \
                     client_order_id.",
                    timeout.as_secs_f64().round(),
                    last_status.as_deref().unwrap_or("unknown")
                ),
                order_id,
                client_order_id: client_order_id.clone(),
                last_status: last_status.clone(),
            })
        };
        let check_failed = |reason: &str, last_status: &Option<String>, cause: Option<Error>| {
            Error::check_failed(OrderCheckFailedError {
                message: format!(
                    "Order {order_id} was accepted, but checking its status failed: {reason} It is not \"not bought\": \
                     check it with get_order({order_id}) or list_orders() and do not buy again with a new \
                     client_order_id."
                ),
                order_id,
                client_order_id: client_order_id.clone(),
                last_status: last_status.clone(),
                cause: cause.map(Box::new),
            })
        };
        let path = format!("/energy/order/api/{order_id}");
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timed_out(&last_status));
            }
            let mut pause = poll_interval;
            // One attempt per poll, cut at the deadline: the loop itself repeats and waits.
            match self.request(
                "GET",
                &path,
                "",
                Purpose::Read,
                None,
                Some(self.timeout.min(remaining)),
                Some(0),
            ) {
                Ok(answer) => {
                    // An answer that came after the deadline is not used.
                    if Instant::now() >= deadline {
                        return Err(timed_out(&last_status));
                    }
                    // The status belongs to this order only when the answer names this order.
                    let named = answer
                        .parsed
                        .as_object()
                        .and_then(|o| whole(o.get("id"), 1));
                    if named != Some(order_id) {
                        return Err(check_failed(
                            &format!("the status answer is not about order {order_id}."),
                            &last_status,
                            None,
                        ));
                    }
                    if let Some(status) = answer.parsed.get("status").and_then(Value::as_str) {
                        last_status = Some(self.redact(status));
                        if is_final_status(status, OrderKind::Api) {
                            return decode(&answer.parsed).map_err(|_| {
                                check_failed(
                                    &format!(
                                        "the status answer of order {order_id} could not be read."
                                    ),
                                    &last_status,
                                    None,
                                )
                            });
                        }
                    }
                }
                Err(Error::Connection(_)) => {}
                Err(Error::Api(error))
                    if error.status == 429 || error.status >= 500 || error.status == 200 =>
                {
                    // Never ask again before the server allows it.
                    if let Some(seconds) = error.retry_after {
                        pause = pause.max(Duration::from_secs(seconds));
                    }
                }
                Err(error) => {
                    return Err(check_failed(&error.to_string(), &last_status, Some(error)))
                }
            }
            if pause >= deadline.saturating_duration_since(Instant::now()) {
                return Err(timed_out(&last_status));
            }
            thread::sleep(pause);
        }
    }

    fn check_client_order_id(&self, value: &str) -> Result<(), Error> {
        // Length in UTF-16 code units: never less than the number of characters, so it fits either way of counting.
        let length = value.encode_utf16().count();
        if !(1..=64).contains(&length) {
            return Err(invalid(
                "client_order_id is required: a string of 1 to 64 characters (UTF-16 code units), unique in your \
                 account. A repeat with the same client_order_id returns the same order and does not charge again.",
            ));
        }
        if let Some(key) = &self.key {
            if value.contains(key.as_str()) {
                return Err(invalid("client_order_id must not contain the API key"));
            }
        }
        Ok(())
    }

    // ---- Transport ----

    fn redact(&self, text: &str) -> String {
        match &self.key {
            Some(key) => text.replace(key.as_str(), "[REDACTED]"),
            None => text.to_string(),
        }
    }

    /// A deep copy with the key removed from every string value; names of fields and numbers stay as they are.
    fn clean(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact(text)),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.clean(v)).collect()),
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(k, v)| (k.clone(), self.clean(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn emit(&self, mut event: LogEvent) {
        if let Some(logger) = &self.logger {
            event.code = event.code.map(|c| self.redact(&c));
            event.request_id = event.request_id.map(|r| self.redact(&r));
            event.message = event.message.map(|m| self.redact(&m));
            // A broken logger must not break a purchase.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| logger(&event)));
        }
    }

    fn unknown_outcome(
        &self,
        client_order_id: &str,
        why: &str,
        last: &Last,
        last_text: &str,
    ) -> Error {
        Error::outcome_unknown(PurchaseOutcomeUnknownError {
            message: self.redact(&format!(
                "Purchase with client_order_id \"{client_order_id}\": the outcome is unknown, it may have been charged. \
                 An attempt may have reached Trengy ({why}); the last answer: {last_text}. Repeat the same purchase \
                 with the same client_order_id and the same parameters (it never charges twice), or find it with \
                 list_orders(). Do not buy again with a new client_order_id."
            )),
            client_order_id: client_order_id.to_string(),
            status: last.status,
            code: last.code.clone(),
            request_id: last.request_id.clone(),
        })
    }

    fn read<T: DeserializeOwned>(
        &self,
        method: &'static str,
        path: &str,
        query: &str,
        auth: bool,
        body: Option<Vec<u8>>,
    ) -> Result<T, Error> {
        let purpose = if auth { Purpose::Read } else { Purpose::Open };
        let answer = self.request(method, path, query, purpose, body, None, None)?;
        decode(&answer.parsed).map_err(|_| {
            Error::api(ApiError {
                message: format!(
                    "{method} {path}: the answer is not a JSON object of the documented form."
                ),
                status: answer.status,
                code: None,
                request_id: answer.request_id,
                retry_after: None,
                details: None,
            })
        })
    }

    /// Reads a confirmation that the checks accepted; if it still cannot be read, the outcome is unknown.
    fn confirmation<T: DeserializeOwned>(
        &self,
        client_order_id: &str,
        confirmed: Answer,
    ) -> Result<T, Error> {
        decode(&confirmed.parsed).map_err(|_| {
            let last = Last {
                status: Some(confirmed.status),
                code: None,
                request_id: confirmed.request_id.clone(),
            };
            self.unknown_outcome(
                client_order_id,
                &format!("HTTP {} without a readable confirmation", confirmed.status),
                &last,
                &format!(
                    "HTTP {}, not a confirmation of an accepted order",
                    confirmed.status
                ),
            )
        })
    }

    /// One HTTP exchange, all of it within `limit`.
    fn exchange(
        &self,
        method: &str,
        url: &str,
        key: Option<&str>,
        data: Option<&[u8]>,
        limit: Duration,
    ) -> Result<(u16, HeaderMap, Vec<u8>), NoAnswer> {
        let mut builder = http::Request::builder().method(method).uri(url);
        if let Some(key) = key {
            builder = builder.header("X-Api-Key", key);
        }
        let response = match data {
            Some(data) => {
                let request = builder
                    .header("Content-Type", "application/json")
                    .body(data.to_vec())
                    .map_err(|e| NoAnswer::new(e.to_string()))?;
                let request = self
                    .agent
                    .configure_request(request)
                    .timeout_global(Some(limit))
                    .build();
                self.agent.run(request)
            }
            None => {
                let request = builder.body(()).map_err(|e| NoAnswer::new(e.to_string()))?;
                let request = self
                    .agent
                    .configure_request(request)
                    .timeout_global(Some(limit))
                    .build();
                self.agent.run(request)
            }
        };
        let mut response = response.map_err(|e| NoAnswer::new(describe(&e)))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        match response.body_mut().read_to_vec() {
            Ok(raw) => Ok((status, headers, raw)),
            Err(ureq::Error::Timeout(_)) => Err(NoAnswer::new("timed out".to_string())),
            // 401 is a refusal by the status alone: a body cut after it changes nothing.
            // Any other cut body has no code read.
            Err(_) if refusal_codes(status) == Some(None) => Ok((status, headers, Vec::new())),
            Err(error) => Err(NoAnswer {
                reason: format!("HTTP {status}, the body was cut: {}", describe(&error)),
                status: Some(status),
                headers: Some(headers),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn request(
        &self,
        method: &'static str,
        path: &str,
        query: &str,
        purpose: Purpose<'_>,
        data: Option<Vec<u8>>,
        timeout: Option<Duration>,
        max_retries: Option<u32>,
    ) -> Result<Answer, Error> {
        let url = format!("{}{}{}", self.base_url, path, query);
        let log_path = format!(
            "{}{}",
            url.parse::<Uri>()
                .map(|u| u.path().to_string())
                .unwrap_or_default(),
            query
        );
        let key = match purpose {
            Purpose::Open => None,
            _ => match &self.key {
                Some(key) => Some(key.as_str()),
                None => {
                    let hint = if self.key_ignored {
                        " (TRENGY_API_KEY is used only with https://trengy.io, not with another base_url)."
                    } else {
                        " or set TRENGY_API_KEY."
                    };
                    return Err(Error::NoApiKey(format!(
                        "{method} {path} needs an API key: pass api_key{hint} Create one at https://trengy.io/account/api-keys"
                    )));
                }
            },
        };
        let purchase = match purpose {
            Purpose::Purchase {
                client_order_id,
                confirms,
            } => Some((client_order_id, confirms)),
            _ => None,
        };
        let retries = max_retries.unwrap_or(self.max_retries);
        let limit = timeout.unwrap_or(self.timeout);
        let cid = purchase.map(|(cid, _)| cid).unwrap_or("");
        // Purchases: why an earlier attempt may have reached Trengy; None while every answer was a refusal.
        let mut may_have_reached: Option<String> = None;

        let mut attempt: u32 = 0;
        loop {
            let (status, headers, raw) =
                match self.exchange(method, &url, key, data.as_deref(), limit) {
                    Ok(answer) => answer,
                    Err(failure) => {
                        let reason = self.redact(&failure.reason);
                        // The headers that did come are kept: the status and X-Request-Id of a cut answer.
                        let cut_id = failure
                            .headers
                            .as_ref()
                            .and_then(|h| header(h, "X-Request-Id"))
                            .map(|v| self.redact(&v));
                        let last = Last {
                            status: failure.status,
                            code: None,
                            request_id: cut_id,
                        };
                        self.emit(LogEvent {
                            event: "connection_error",
                            method,
                            path: log_path.clone(),
                            attempt,
                            status: failure.status,
                            code: None,
                            request_id: None,
                            delay: None,
                            message: Some(reason.clone()),
                        });
                        if purchase.is_some() && may_have_reached.is_none() {
                            may_have_reached = Some(if failure.status.is_some() {
                                reason.clone()
                            } else {
                                format!("connection failed: {reason}")
                            });
                        }
                        if attempt < retries {
                            let delay = backoff(attempt).min(self.max_retry_delay);
                            self.emit(LogEvent {
                                event: "retry",
                                method,
                                path: log_path.clone(),
                                attempt,
                                status: None,
                                code: None,
                                request_id: None,
                                delay: Some(delay),
                                message: None,
                            });
                            thread::sleep(delay);
                            attempt += 1;
                            continue;
                        }
                        if purchase.is_some() {
                            let last_text = if failure.status.is_some() {
                                reason.clone()
                            } else {
                                format!("no answer ({reason})")
                            };
                            let why = may_have_reached.clone().unwrap_or(reason);
                            return Err(self.unknown_outcome(cid, &why, &last, &last_text));
                        }
                        return Err(Error::Connection(ConnectionError {
                            message: format!("{method} {path}: connection failed ({reason})."),
                        }));
                    }
                };

            let text = String::from_utf8_lossy(&raw).into_owned();
            let parsed: Option<Value> = if text.is_empty() {
                None
            } else {
                serde_json::from_str(&text).ok()
            };
            let is_json = parsed.is_some();
            let parsed = parsed.unwrap_or(Value::Null);
            let object = parsed.as_object();
            let code = object
                .and_then(|o| o.get("code"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let header_id = header(&headers, "X-Request-Id");
            let body_id = object
                .and_then(|o| o.get("requestId"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let last = Last {
                status: Some(status),
                code: code.as_deref().map(|c| self.redact(c)),
                request_id: header_id.clone().or(body_id).map(|r| self.redact(&r)),
            };
            self.emit(LogEvent {
                event: "response",
                method,
                path: log_path.clone(),
                attempt,
                status: Some(status),
                code: last.code.clone(),
                request_id: last.request_id.clone(),
                delay: None,
                message: None,
            });

            if (200..300).contains(&status) {
                if let Some((_, confirms)) = purchase {
                    if let Some(confirmed) = if is_json { confirms(&parsed) } else { None } {
                        return Ok(Answer {
                            parsed: confirmed,
                            status,
                            request_id: last.request_id,
                        });
                    }
                    return Err(self.unknown_outcome(
                        cid,
                        &format!("HTTP {status} without a readable confirmation"),
                        &last,
                        &format!("HTTP {status}, not a confirmation of an accepted order"),
                    ));
                }
                if !is_json {
                    return Err(Error::api(ApiError {
                        message: format!("{method} {path}: the answer is not JSON."),
                        status,
                        code: None,
                        request_id: last.request_id,
                        retry_after: None,
                        details: None,
                    }));
                }
                return Ok(Answer {
                    parsed,
                    status,
                    request_id: last.request_id,
                });
            }

            let retry_after = header(&headers, "Retry-After").and_then(|v| parse_retry_after(&v));
            let content_type = header(&headers, "Content-Type").unwrap_or_default();
            if purchase.is_some()
                && !is_documented_refusal(
                    status,
                    &media_type(&content_type),
                    object,
                    code.as_deref(),
                )
                && may_have_reached.is_none()
            {
                may_have_reached = Some(match &last.code {
                    Some(code) => format!("HTTP {status} {code}"),
                    None => format!("HTTP {status}"),
                });
            }
            let retryable = status == 429
                || status == 503
                || (purchase.is_none() && (status == 502 || status == 504));
            if retryable && attempt < retries {
                let delay = match retry_after {
                    Some(seconds) => Duration::from_secs(seconds),
                    None => backoff(attempt).min(self.max_retry_delay),
                };
                if delay <= self.max_retry_delay {
                    self.emit(LogEvent {
                        event: "retry",
                        method,
                        path: log_path.clone(),
                        attempt,
                        status: Some(status),
                        code: last.code.clone(),
                        request_id: last.request_id.clone(),
                        delay: Some(delay),
                        message: None,
                    });
                    thread::sleep(delay);
                    attempt += 1;
                    continue;
                }
            }

            let message = if (300..400).contains(&status) {
                format!("{method} {path}: HTTP {status}, redirect refused (the API key is never sent to another address).")
            } else {
                let describe = match object {
                    Some(o) => o
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| o.get("title").and_then(Value::as_str))
                        .map(str::to_string),
                    None if !text.is_empty() => Some(text.chars().take(200).collect()),
                    None => None,
                };
                let mut message = format!("{method} {path}: HTTP {status}");
                if let Some(code) = code.as_deref().filter(|c| !c.is_empty()) {
                    message.push(' ');
                    message.push_str(code);
                }
                if let Some(describe) = describe.filter(|d| !d.is_empty()) {
                    message.push_str(": ");
                    message.push_str(&describe);
                }
                if let Some(id) = header_id.as_deref().filter(|i| !i.is_empty()) {
                    message.push_str(&format!(" (X-Request-Id {id})"));
                }
                message
            };
            let message = self.redact(&message);
            if let Some(why) = may_have_reached.as_deref().filter(|_| purchase.is_some()) {
                return Err(self.unknown_outcome(cid, why, &last, &message));
            }
            let details = object.map(|o| match self.clean(&Value::Object(o.clone())) {
                Value::Object(cleaned) => cleaned,
                _ => Map::new(),
            });
            return Err(Error::api(ApiError {
                message,
                status,
                code: last.code,
                request_id: last.request_id,
                retry_after,
                details,
            }));
        }
    }
}

type Confirms<'a> = &'a dyn Fn(&Value) -> Option<Value>;

#[derive(Clone, Copy)]
enum Purpose<'a> {
    Open,
    Read,
    Purchase {
        client_order_id: &'a str,
        confirms: Confirms<'a>,
    },
}

struct Answer {
    parsed: Value,
    status: u16,
    request_id: Option<String>,
}

struct Last {
    status: Option<u16>,
    code: Option<String>,
    request_id: Option<String>,
}

/// No whole answer. `status` and `headers` are set when the headers came and the body was cut.
struct NoAnswer {
    reason: String,
    status: Option<u16>,
    headers: Option<HeaderMap>,
}

impl NoAnswer {
    fn new(reason: String) -> Self {
        NoAnswer {
            reason,
            status: None,
            headers: None,
        }
    }
}

fn describe(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "timed out".to_string(),
        other => other.to_string(),
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
}

fn json_bytes<T: Serialize>(body: &T) -> Result<Vec<u8>, Error> {
    // The body is serialized once: every repeat sends exactly the same bytes.
    serde_json::to_vec(body)
        .map_err(|e| invalid(&format!("the request cannot be written as JSON: {e}")))
}

fn require_int(name: &str, value: i64, minimum: i64, maximum: Option<i64>) -> Result<i64, Error> {
    if value < minimum || maximum.is_some_and(|m| value > m) {
        let upto = maximum.map(|m| format!(" to {m}")).unwrap_or_default();
        return Err(invalid(&format!(
            "{name} must be a whole number from {minimum}{upto}"
        )));
    }
    Ok(value)
}

/// 1 to 20 items, each with an address and exactly one of resource_value and transfers, the same one for all.
fn require_items(items: &[BatchItem]) -> Result<(), Error> {
    if items.is_empty() || items.len() > 20 {
        return Err(invalid("items must be a list of 1 to 20 recipients"));
    }
    for (index, item) in items.iter().enumerate() {
        if item.receive_address.is_empty() {
            return Err(invalid(&format!(
                "items[{index}].receive_address is required: a TRON address"
            )));
        }
        if item.resource_value.is_some() == item.transfers.is_some() {
            return Err(invalid(&format!(
                "items[{index}] needs exactly one of resource_value and transfers"
            )));
        }
        if let Some(value) = item.resource_value {
            require_int(
                &format!("items[{index}].resource_value"),
                value,
                MIN_RESOURCE_VALUE,
                None,
            )?;
        }
        if let Some(transfers) = item.transfers {
            require_int(&format!("items[{index}].transfers"), transfers, 1, Some(30))?;
        }
        if item.transfers.is_some() != items[0].transfers.is_some() {
            return Err(invalid(
                "use transfers for every item or resource_value for every item",
            ));
        }
    }
    Ok(())
}

/// A whole number of an answer within the safe range: 17 and 17.0 are 17.
fn whole(value: Option<&Value>, minimum: i64) -> Option<i64> {
    let number = value?.as_number()?;
    let f = if let Some(i) = number.as_i64() {
        i as f64
    } else if let Some(u) = number.as_u64() {
        u as f64
    } else {
        number.as_f64()?
    };
    if !f.is_finite() || f.fract() != 0.0 || f < minimum as f64 || f > MAX_SAFE_INT {
        return None;
    }
    Some(f as i64)
}

/// A copy where every whole number within the safe range is an integer, so 17.0 reads as 17.
fn normalize(value: &Value) -> Value {
    match value {
        Value::Number(n)
            if n.as_f64()
                .is_some_and(|f| f.fract() == 0.0 && f.abs() <= MAX_SAFE_INT)
                && !n.is_i64()
                && !n.is_u64() =>
        {
            Value::Number(Number::from(n.as_f64().unwrap_or_default() as i64))
        }
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(k, v)| (k.clone(), normalize(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, serde_json::Error> {
    if !value.is_object() {
        return Err(serde::de::Error::custom("not a JSON object"));
    }
    serde_json::from_value(normalize(value))
}

fn media_type(header: &str) -> String {
    header
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// `Some(None)` - a refusal by status alone; `Some(Some(codes))` - by these codes; `None` - never a refusal.
fn refusal_codes(status: u16) -> Option<Option<&'static [&'static str]>> {
    PURCHASE_REFUSALS
        .iter()
        .find(|(s, _)| *s == status)
        .map(|(_, codes)| *codes)
}

/// `errors` of a validation problem: a non-empty object whose every value is an array of strings.
fn is_validation_errors(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Object(object)) => {
            !object.is_empty()
                && object.values().all(|items| {
                    items
                        .as_array()
                        .is_some_and(|list| list.iter().all(Value::is_string))
                })
        }
        _ => false,
    }
}

/// Whether an answer to a purchase is a refusal the contract documents, by status, code and form together.
fn is_documented_refusal(
    status: u16,
    media_type: &str,
    object: Option<&Map<String, Value>>,
    code: Option<&str>,
) -> bool {
    let Some(allowed) = refusal_codes(status) else {
        return false;
    };
    let Some(allowed) = allowed else { return true };
    let Some(object) = object else { return false };
    if media_type == "application/json" {
        return code.is_some_and(|c| allowed.contains(&c));
    }
    status == 400
        && media_type == "application/problem+json"
        && !object.contains_key("code")
        && is_validation_errors(object.get("errors"))
}

/// An order of an answer with its whole `id`, or None when it has no valid `id` and `status`.
fn order_summary(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    object.get("status")?.as_str()?;
    let id = whole(object.get("id"), 1)?;
    let mut copy = object.clone();
    copy.insert("id".into(), Value::from(id));
    Some(Value::Object(copy))
}

/// The answer of POST /energy/order when it is a readable confirmation of an accepted order.
fn confirms_order(data: &Value) -> Option<Value> {
    let mut order = order_summary(data)?;
    let charged = whole(order.get("chargedInSun"), 0)?;
    order
        .as_object_mut()?
        .insert("chargedInSun".into(), Value::from(charged));
    Some(order)
}

/// The answer of POST /energy/orders when it confirms one accepted order per item: `orders` is a JSON array.
fn confirms_batch(data: &Value, count: usize) -> Option<Value> {
    let object = data.as_object()?;
    let orders = object.get("orders")?.as_array()?;
    if orders.len() != count {
        return None;
    }
    let charged = whole(object.get("chargedInSun"), 0)?;
    let orders = orders
        .iter()
        .map(order_summary)
        .collect::<Option<Vec<_>>>()?;
    let mut copy = object.clone();
    copy.insert("orders".into(), Value::Array(orders));
    copy.insert("chargedInSun".into(), Value::from(charged));
    Some(Value::Object(copy))
}

fn parse_retry_after(value: &str) -> Option<u64> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse().ok();
    }
    let moment = httpdate::parse_http_date(value).ok()?;
    let seconds = moment
        .duration_since(SystemTime::now())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    Some((seconds + 0.999).floor() as u64)
}

fn backoff(attempt: u32) -> Duration {
    let base = (0.5 * 2f64.powi(attempt as i32)).min(8.0);
    Duration::from_secs_f64(base * (0.5 + random() / 2.0))
}

/// A random number in [0, 1) for the jitter of repeats; it needs no strength.
fn random() -> f64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}
