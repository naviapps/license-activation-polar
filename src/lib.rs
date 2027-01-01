//! [Polar](https://polar.sh/) license keys for [`license_activation`].
//!
//! [`Polar`] answers the requests of a [`License`](license_activation::License). It uses the
//! public endpoints for customers, so an application never contains an access token.
//!
//! ```no_run
//! use std::sync::Mutex;
//!
//! use license_activation::{Error, License};
//! use license_activation_polar::Polar;
//!
//! async fn activate(license: &Mutex<License>, polar: &Polar, key: &str) -> Result<(), Error> {
//!     let request = license.lock().unwrap().activate(key)?;
//!     let answer = polar.send(request.kind()).await;
//!     license.lock().unwrap().complete(request, answer)
//! }
//! ```
#![warn(missing_docs)]

mod client;
mod config;
mod protocol;

pub use client::Polar;
pub use config::{Config, ConfigError, Environment};

/// The [`source`](license_activation::Activation::source) of licenses from Polar.
pub const SOURCE: &str = "polar";

#[cfg(all(doctest, target_os = "macos"))]
#[doc = include_str!("../README.md")]
struct Readme;
