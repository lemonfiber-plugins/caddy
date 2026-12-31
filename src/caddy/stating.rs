//! The table Caddy runs, answered by Caddy itself: each configuration written carries the
//! table it was written from, so the one Caddy started with is told from the one on disk.
//!
//! Caddy reads its configuration as it starts and nothing else, and its admin API, which
//! could answer the running one, is off: that API also takes a new configuration from
//! whoever reaches it, and every service behind a route does. So a server of its own answers
//! the table, on a port no route is made to and the project publishes nowhere. A port Caddy
//! listens on is open to each service it shares a network with, so it answers the token
//! derived from the plugin's key alone, and nothing to anyone else. The table holds names,
//! hosts, ports and the names of certificate files, and no key, password or certificate.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use lemonfiber_ports::service::Routing;
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::written::{digest, hex};

/// The port Caddy answers its table on inside its container, which no route is made to.
pub const PORT: u16 = 9181;

/// The path Caddy answers its table at.
pub const PATH: &str = "/lemonfiber/table";

/// The server answering the table alone.
pub const SERVER: &str = "lemonfiber-table";

/// What the token is derived from the plugin's key for.
const PURPOSE: &[u8] = b"the table caddy runs";

/// The token Caddy answers its table to, derived from the plugin's `key`.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    /// The token of `key`.
    #[must_use]
    pub fn of(key: &str) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
        Self(hex(hmac::sign(&key, PURPOSE).as_ref()))
    }

    /// The token itself.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// The `Authorization` header presenting it, which Caddy writes in no log.
    #[must_use]
    pub fn header(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

/// What a configuration says of itself: the table it was written from, and the digest of the
/// rest of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stated {
    /// The table.
    pub table: Routing,
    /// The digest of the configuration, without the server that states it.
    pub configuration: String,
}

impl Stated {
    /// What `configuration`, written from `table`, says of itself.
    #[must_use]
    pub fn of(table: &Routing, configuration: &Value) -> Self {
        Self {
            table: table.clone(),
            configuration: digest(&[configuration.to_string().as_bytes()]),
        }
    }

    /// What `body`, as Caddy answered it, says; nothing where it says none.
    #[must_use]
    pub fn read(body: &str) -> Option<Self> {
        let said = STANDARD.decode(body.trim()).ok()?;
        serde_json::from_slice(&said).ok()
    }

    /// It as Caddy answers it: in base64, so no part of it reads as a placeholder of Caddy's.
    fn body(&self) -> String {
        STANDARD.encode(serde_json::to_vec(self).unwrap_or_default())
    }

    /// The server answering it to `token`, and that there is nothing to anyone else.
    #[must_use]
    pub fn server(&self, token: &Token) -> Value {
        json!({
            "listen": [format!(":{PORT}")],
            "automatic_https": { "disable": true },
            "routes": [
                {
                    "match": [{
                        "path": [PATH],
                        "header": { "Authorization": [token.header()] },
                    }],
                    "handle": [{ "handler": "static_response", "body": self.body() }],
                    "terminal": true,
                },
                { "handle": [{ "handler": "static_response", "status_code": 404 }] },
            ],
        })
    }
}

#[cfg(test)]
mod tests;
