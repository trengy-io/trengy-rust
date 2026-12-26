//! Types of the Trengy API v1 (<https://trengy.io/api/v1/openapi.json>).
//!
//! The API only adds fields in v1. Every answer type keeps the fields it does not list in `extra`,
//! so a new field is never an error.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// GET /energy/info
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnergyInfo {
    pub is_system_active: bool,
    pub maximum_energy_available: i64,
    pub energy_unit_price_in_sun: i64,
    pub min_energy_order_amount: i64,
    pub deposit_address: Option<String>,
    pub server_time: String,
    /// Fields that are not listed above, such as the extended ones.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// GET /energy/order/{depositHash}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepositOrder {
    pub deposit_hash: String,
    pub delegation_hash: Option<String>,
    pub refund_hash: Option<String>,
    pub status: String,
    pub created: String,
    pub executed: String,
    pub target_address: Option<String>,
    pub deposit_amount: f64,
    pub energy_amount: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// POST /energy/order
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrderResponse {
    pub id: i64,
    pub status: String,
    pub charged_in_sun: i64,
    pub price_in_sun: i64,
    pub balance: f64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// GET /energy/order/api/{id}; also an item of batch answers and of the order list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiOrder {
    pub id: i64,
    pub client_order_id: Option<String>,
    pub status: String,
    pub receive_address: String,
    pub resource_value: i64,
    pub rent_duration_in_hours: i64,
    pub charged_in_sun: i64,
    pub delegation_hash: Option<String>,
    pub created: String,
    pub updated: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// GET /account/recharge-address
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RechargeAddress {
    pub address: Option<String>,
    pub ready: bool,
    pub next_change_allowed_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// GET /account/info
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub balance: f64,
    pub energy_unit_price_in_sun: i64,
    pub recharge_address: RechargeAddress,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// GET /account/balance
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountBalance {
    pub balance: f64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One recipient of a batch or a quote: give `resource_value` or `transfers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchItem {
    pub receive_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_value: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfers: Option<i64>,
}

impl BatchItem {
    /// An item with an amount of Energy (at least 32000).
    pub fn energy(receive_address: impl Into<String>, resource_value: i64) -> Self {
        BatchItem {
            receive_address: receive_address.into(),
            resource_value: Some(resource_value),
            transfers: None,
        }
    }

    /// An item with a number of USDT transfers (1 to 30).
    pub fn transfers(receive_address: impl Into<String>, transfers: i64) -> Self {
        BatchItem {
            receive_address: receive_address.into(),
            resource_value: None,
            transfers: Some(transfers),
        }
    }
}

/// POST /energy/orders
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrdersResponse {
    pub orders: Vec<ApiOrder>,
    pub charged_in_sun: i64,
    pub price_in_sun: i64,
    pub balance: f64,
    pub balance_sun: String,
    pub replayed: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// GET /energy/orders
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrdersPage {
    pub orders: Vec<ApiOrder>,
    pub page: i64,
    pub limit: i64,
    pub has_more: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One item of a quote answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteItem {
    pub receive_address: String,
    pub resource_value: i64,
    pub transfers: Option<i64>,
    pub charged_in_sun: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// POST /energy/quote
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteResponse {
    pub items: Vec<QuoteItem>,
    pub charged_in_sun: i64,
    pub price_in_sun: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Body of a refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusinessError {
    pub code: String,
    pub message: String,
}

/// What `buy_and_wait` returns.
#[derive(Debug, Clone, PartialEq)]
pub enum BuyAndWaitResult {
    /// The order in `ResourcesDelegated` or `Refunded`.
    Order(ApiOrder),
    /// The purchase answer already had a final status (a repeat of a finished order): it is returned as it
    /// is, without a delegation hash. `get_order` has it.
    Accepted(CreateOrderResponse),
}

impl BuyAndWaitResult {
    /// The final status: `ResourcesDelegated` (delivered) or `Refunded` (not delivered, money back).
    pub fn status(&self) -> &str {
        match self {
            BuyAndWaitResult::Order(order) => &order.status,
            BuyAndWaitResult::Accepted(accepted) => &accepted.status,
        }
    }

    /// The order number.
    pub fn id(&self) -> i64 {
        match self {
            BuyAndWaitResult::Order(order) => order.id,
            BuyAndWaitResult::Accepted(accepted) => accepted.id,
        }
    }
}
