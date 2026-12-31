use lemonfiber_ports::service::{Routing, Tls};

use super::{Stated, Token, PORT};
use crate::caddy::config;

fn stated() -> Stated {
    let table = Routing {
        tls: Tls::Automatic,
        routes: Vec::new(),
    };
    Stated::of(&table, &config::rendered(&table).unwrap_or_default())
}

#[test]
fn it_reads_back_what_a_configuration_says_and_nothing_from_another_answer() {
    assert_eq!(Stated::read(&stated().body()), Some(stated()));
    for other in ["", "not base64!", "e30="] {
        assert_eq!(Stated::read(other), None);
    }
}

#[test]
fn the_token_is_of_the_key_and_is_not_the_key() {
    let key: String = ('a'..='p').collect();

    assert_eq!(Token::of(&key).header(), Token::of(&key).header());
    assert_ne!(Token::of(&key).header(), Token::of("another").header());
    assert!(!Token::of(&key).header().contains(&key));
}

/// Every service behind a route shares a network with Caddy, so one route asks for the token
/// and the other answers that there is nothing.
#[test]
fn the_table_is_answered_to_the_token_alone() {
    let token = Token::of("key");
    let server = stated().server(&token);

    assert_eq!(
        server.pointer("/listen"),
        Some(&serde_json::json!([format!(":{PORT}")]))
    );
    assert_eq!(
        server.pointer("/routes/0/match/0/header/Authorization"),
        Some(&serde_json::json!([token.header()]))
    );
    assert_eq!(
        server.pointer("/routes/1"),
        Some(&serde_json::json!({
            "handle": [{ "handler": "static_response", "status_code": 404 }]
        }))
    );
}
