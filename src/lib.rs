//! Official Rust client for the [Trengy](https://trengy.io) API: rent TRON Energy for your USDT TRC-20
//! transfers. API guide: <https://trengy.io/developers>
//!
//! The client is blocking (it uses [ureq](https://crates.io/crates/ureq)); call it from a thread, or from `spawn_blocking` in async code.
//!
//! Get the current price. No key is needed:
//!
//! ```no_run
//! let trengy = trengy::Trengy::new()?;
//! let info = trengy.get_energy_info(false)?;
//! println!("{} {} {}", info.is_system_active, info.energy_unit_price_in_sun, info.min_energy_order_amount);
//! # Ok::<(), trengy::Error>(())
//! ```
//!
//! Buy Energy and wait for delivery. Save the request before it is sent:
//!
//! ```no_run
//! use trengy::{CreateOrderRequest, Error, Trengy, WaitOptions};
//!
//! let trengy = Trengy::builder().api_key(std::env::var("TRENGY_API_KEY").unwrap()).build()?;
//! let request = CreateOrderRequest {
//!     receive_address: "<recipient address>".into(), // TRON address that gets the Energy
//!     resource_value: 65000,                          // Energy units
//!     client_order_id: "order-2026-001".into(),       // your own unique order number
//!     expected_price: Some(trengy.get_account_info()?.energy_unit_price_in_sun), // refuse if the price changed
//! };
//! // Save the request now, before it is sent.
//!
//! match trengy.buy_and_wait(&request, &WaitOptions::default()) {
//!     // ResourcesDelegated: delivered. Refunded: not delivered, the money is back on the balance.
//!     Ok(result) => println!("Final status: {}", result.status()),
//!     // Accepted and paid. Do not buy again: check it later with get_order.
//!     Err(Error::WaitTimeout(e)) => println!("Accepted, check later: {}", e.order_id),
//!     Err(Error::OrderCheckFailed(e)) => println!("Accepted, check later: {}", e.order_id),
//!     // Maybe paid. Send the same request again, with the same client_order_id.
//!     Err(Error::PurchaseOutcomeUnknown(e)) => println!("Outcome unknown, repeat: {}", e.client_order_id),
//!     // A refusal or a wrong argument: this call charged nothing.
//!     Err(e) => return Err(e),
//! }
//! # Ok::<(), trengy::Error>(())
//! ```
#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

mod client;
mod error;
pub mod types;

pub use client::{
    is_final_status, CreateOrderRequest, CreateOrdersRequest, LogEvent, OrderKind, Trengy,
    TrengyBuilder, WaitOptions, API_ORDER_FINAL_STATUSES, DEFAULT_BASE_URL,
    DEPOSIT_ORDER_FINAL_STATUSES, PURCHASE_REFUSALS, VERSION,
};
pub use error::{
    ApiError, ApiErrorKind, ConnectionError, Error, OrderCheckFailedError,
    PurchaseOutcomeUnknownError, WaitTimeoutError, ERROR_CODES,
};
pub use types::{
    AccountBalance, AccountInfo, ApiOrder, BatchItem, BusinessError, BuyAndWaitResult,
    CreateOrderResponse, DepositOrder, EnergyInfo, OrdersPage, OrdersResponse, QuoteItem,
    QuoteResponse, RechargeAddress,
};
