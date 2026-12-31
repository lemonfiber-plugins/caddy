use std::path::{Path, PathBuf};
use std::sync::Arc;

use lemonfiber_adapter_kit::endpoint::Endpoint;
use lemonfiber_ports::http::{Http, Request, Response, Unreachable};
use lemonfiber_ports::service::{Applied, Failure, Proxying, Route, Routing, Tls};

use super::stating::{self, Stated, Token};
use super::written::Record;
use super::{config, unrouted, Caddy, CHANGED, CONFIGURATION, SERVICE, SHIPPED, TABLE, UNREAD};
use crate::adapter::{SERVING, STATING};

/// Caddy as it answers plain HTTP: its front redirected, and the table the configuration
/// `runs` reads says it states, to the token that configuration names; reached by nothing
/// where it does not run.
struct Plain<F>(Option<F>);

#[async_trait::async_trait]
impl<F: Fn() -> String + Send + Sync> Http for Plain<F> {
    async fn send(&self, request: &Request) -> Result<Response, Unreachable> {
        let refused = || Unreachable::once(&request.url, "connection refused");
        let runs = self.0.as_ref().ok_or_else(refused)?();
        let answer = |status, body: &str| Response {
            status,
            headers: Vec::new(),
            body: body.to_owned(),
        };
        if request.url == format!("{SERVING}/") {
            return Ok(answer(307, ""));
        }
        assert_eq!(request.url, format!("{STATING}{}", stating::PATH));
        let runs: serde_json::Value = serde_json::from_str(&runs).unwrap_or_default();
        let server = runs
            .pointer("/apps/http/servers")
            .and_then(|servers| servers.get(stating::SERVER))
            .ok_or_else(refused)?;
        let text = |at: &str| server.pointer(at).and_then(serde_json::Value::as_str);
        let named = text("/routes/0/match/0/header/Authorization/0");
        let shown = request
            .headers
            .iter()
            .find(|(name, _)| name == "Authorization");
        Ok(if named == shown.map(|(_, token)| token.as_str()) {
            answer(200, text("/routes/0/handle/0/body").unwrap_or_default())
        } else {
            answer(404, "")
        })
    }
}

/// The Caddy at `directory` running the configuration `runs` reads, and none running where
/// there is none, its adapter keyed with `key`.
fn keyed<F: Fn() -> String + Send + Sync + 'static>(
    directory: &Path,
    runs: Option<F>,
    key: &str,
) -> Caddy {
    let http = Arc::new(Plain(runs));
    Caddy::at(
        directory,
        Endpoint::new(http.clone(), SERVING, SERVICE),
        (http, Token::of(key)),
    )
}

/// The Caddy at `directory`, restarted by whoever writes its configuration, where it runs.
pub(crate) fn restarted(directory: &Path, runs: bool) -> Caddy {
    let at = directory.join(CONFIGURATION);
    let read = move || std::fs::read_to_string(&at).unwrap_or_default();
    keyed(directory, runs.then_some(read), "key")
}

/// What a Caddy that is started again on its own runs.
type Runs = Arc<std::sync::Mutex<String>>;

/// The Caddy at `directory` running what `runs` holds, its adapter keyed with `key`.
fn started(directory: &Path, runs: &Runs, key: &str) -> Caddy {
    let held = Arc::clone(runs);
    let read = move || held.lock().map(|held| held.clone()).unwrap_or_default();
    keyed(directory, Some(read), key)
}

/// The Caddy at `directory` started again: `runs` holds what is there now.
fn start(directory: &Directory, runs: &Runs) {
    if let Ok(mut held) = runs.lock() {
        *held = directory.file(CONFIGURATION);
    }
}

/// A configuration directory of its own, removed when dropped.
struct Directory(PathBuf);

impl Directory {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("caddy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::create_dir_all(&path);
        Self(path)
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn table() -> Routing {
    Routing {
        tls: Tls::Automatic,
        routes: vec![Route {
            name: "watch.home.example".to_owned(),
            host: "door".to_owned(),
            port: 8096,
            lan: None,
        }],
    }
}

fn caddy(directory: &Path) -> Caddy {
    restarted(directory, true)
}

#[tokio::test]
async fn it_answers_only_while_its_directory_is_there_and_caddy_answers_plain_http() {
    let directory = Directory::new("answering");

    assert!(caddy(&directory.0).answers().await);
    assert!(!restarted(&directory.0, false).answers().await);
}

#[tokio::test]
async fn a_table_applied_is_written_as_caddys_configuration_and_reads_back() {
    let directory = Directory::new("applied");
    let caddy = caddy(&directory.0);

    assert!(matches!(
        caddy.apply(&table()).await,
        Ok(Applied::OnRestart)
    ));

    let mut written: serde_json::Value =
        serde_json::from_str(&directory.file(CONFIGURATION)).unwrap_or_default();
    let stating = written
        .pointer_mut("/apps/http/servers")
        .and_then(serde_json::Value::as_object_mut)
        .and_then(|servers| servers.remove(stating::SERVER));
    assert!(stating.is_some());
    assert_eq!(Some(written), config::rendered(&table()).ok());
    assert_eq!(caddy.routing().await.ok(), Some(table()));
    assert!(!directory.file(TABLE).is_empty());
}

/// The core applies a table where another is answered, so a restart that did not come through
/// is owed until Caddy runs the one written.
#[tokio::test]
async fn a_caddy_not_started_again_answers_the_table_it_still_serves() {
    let directory = Directory::new("owed");
    let runs = Runs::default();
    let caddy = started(&directory.0, &runs, "key");
    assert!(caddy.apply(&table()).await.is_ok());
    start(&directory, &runs);
    assert_eq!(caddy.routing().await.ok(), Some(table()));

    assert!(caddy.apply(&grown()).await.is_ok());

    assert_eq!(caddy.routing().await.ok(), Some(table()));
    start(&directory, &runs);
    assert_eq!(caddy.routing().await.ok(), Some(grown()));
}

#[tokio::test]
async fn a_caddy_that_does_not_run_is_unavailable_and_not_one_without_routes() {
    let directory = Directory::new("stopped");
    assert!(caddy(&directory.0).apply(&table()).await.is_ok());

    let stopped = restarted(&directory.0, false).routing().await;

    assert!(matches!(stopped, Err(Failure::Unavailable { .. })));
}

/// A Caddy whose table is not answered, for why it holds.
struct Late(Unreachable);

#[async_trait::async_trait]
impl Http for Late {
    async fn send(&self, _request: &Request) -> Result<Response, Unreachable> {
        Err(self.0.clone())
    }
}

/// A Caddy that answers and is slow to say what it runs is not one that states no table, for
/// which it would be written and started again.
#[tokio::test]
async fn a_table_answered_too_late_is_not_one_that_is_not_stated() {
    let directory = Directory::new("late");
    let caddy = caddy(&directory.0);
    assert!(caddy.apply(&table()).await.is_ok());
    let refused = Unreachable::once(STATING, "no answer");
    let late = Unreachable {
        connected: true,
        ..refused.clone()
    };
    let asked = |why| {
        Caddy::at(
            &directory.0,
            Endpoint::new(Arc::new(Plain(Some(String::new))), SERVING, SERVICE),
            (Arc::new(Late(why)), Token::of("key")),
        )
    };

    assert!(matches!(
        asked(late).routing().await,
        Err(Failure::Unavailable { .. })
    ));
    assert_eq!(
        asked(refused).routing().await.ok(),
        Some(unrouted(Tls::Automatic))
    );
}

/// A Caddy installed before its configuration stated its table runs one that states none: it
/// is written again, and answers its table once it has started with it.
#[tokio::test]
async fn a_configuration_that_states_no_table_is_written_again_until_caddy_runs_it() {
    let directory = Directory::new("unstated");
    let before = config::rendered(&table()).unwrap_or_default().to_string();
    let runs = Runs::new(std::sync::Mutex::new(before.clone()));
    let record = serde_json::to_string(&Record::of(table(), before.as_bytes(), None)).ok();
    put(&directory, &(record, Some(before)));
    let caddy = started(&directory.0, &runs, "key");

    for _ in 0..2 {
        assert_eq!(caddy.routing().await.ok(), Some(unrouted(Tls::Automatic)));
        assert!(caddy.apply(&table()).await.is_ok());
    }

    start(&directory, &runs);
    assert_eq!(caddy.routing().await.ok(), Some(table()));
}

/// The configuration one key had written states the table to that key's token alone.
#[tokio::test]
async fn a_key_changed_since_has_the_table_written_again() {
    let directory = Directory::new("rekeyed");
    let runs = Runs::default();
    assert!(started(&directory.0, &runs, "key")
        .apply(&table())
        .await
        .is_ok());
    start(&directory, &runs);
    let caddy = started(&directory.0, &runs, "another");

    assert_eq!(caddy.routing().await.ok(), Some(unrouted(Tls::Automatic)));
    assert!(caddy.apply(&table()).await.is_ok());
    start(&directory, &runs);

    assert_eq!(caddy.routing().await.ok(), Some(table()));
}

/// The table is the one wanted and what serves it is not, so the core has to write it again.
#[tokio::test]
async fn a_table_served_by_a_configuration_written_otherwise_is_written_again() {
    let directory = Directory::new("served-otherwise");
    let runs = Runs::default();
    let caddy = started(&directory.0, &runs, "key");
    assert!(caddy.apply(&table()).await.is_ok());
    let otherwise = Stated::of(&table(), &serde_json::json!({})).server(&Token::of("key"));
    if let Ok(mut held) = runs.lock() {
        let mut servers = serde_json::Map::new();
        servers.insert(stating::SERVER.to_owned(), otherwise);
        *held = serde_json::json!({ "apps": { "http": { "servers": servers } } }).to_string();
    }

    assert_eq!(caddy.routing().await.ok(), Some(unrouted(Tls::Automatic)));
}

#[tokio::test]
async fn nothing_written_yet_reads_as_no_route() {
    let directory = Directory::new("unwritten");
    let _ = std::fs::write(
        directory.0.join(CONFIGURATION),
        "{\"admin\": {\"disabled\": true}}",
    );

    assert_eq!(
        caddy(&directory.0).routing().await.ok(),
        Some(Routing {
            tls: Tls::Automatic,
            routes: Vec::new(),
        })
    );
}

#[tokio::test]
async fn a_configuration_changed_by_hand_is_refused_rather_than_read() {
    let directory = Directory::new("edited");
    let caddy = caddy(&directory.0);
    assert!(caddy.apply(&table()).await.is_ok());
    let _ = std::fs::write(
        directory.0.join(CONFIGURATION),
        "{\"admin\": {\"listen\": \"localhost:2019\"}}",
    );

    assert!(matches!(
        caddy.routing().await,
        Err(Failure::Disallowed { .. })
    ));
    assert!(matches!(
        caddy.reload().await,
        Err(Failure::Disallowed { .. })
    ));
}

#[tokio::test]
async fn a_reload_reads_the_written_table_and_writes_nothing() {
    let directory = Directory::new("reloaded");
    let caddy = caddy(&directory.0);
    assert!(caddy.apply(&table()).await.is_ok());
    let before = directory.file(CONFIGURATION);

    assert!(matches!(caddy.reload().await, Ok(Applied::OnRestart)));

    assert_eq!(directory.file(CONFIGURATION), before);
}

#[tokio::test]
async fn a_route_carrying_a_directive_is_refused_before_anything_is_written() {
    let directory = Directory::new("unnamed");
    let caddy = caddy(&directory.0);
    let mut unnamed = table();
    unnamed.routes = vec![Route {
        name: "a}\n:80 {\n\tfile_server".to_owned(),
        host: "door".to_owned(),
        port: 8096,
        lan: None,
    }];

    assert!(matches!(
        caddy.apply(&unnamed).await,
        Err(Failure::Refused { .. })
    ));
    assert!(directory.file(CONFIGURATION).is_empty());
    assert!(directory.file(TABLE).is_empty());
}

#[tokio::test]
async fn a_directory_that_is_not_there_is_unavailable() {
    let caddy = caddy(Path::new("/nonexistent/caddy-configuration"));

    assert!(!caddy.answers().await);
    assert!(matches!(
        caddy.apply(&table()).await,
        Err(Failure::Unavailable { .. })
    ));
}

#[tokio::test]
async fn a_table_that_cannot_be_read_is_refused() {
    let directory = Directory::new("unreadable");
    let _ = std::fs::write(directory.0.join(TABLE), "not json");

    assert!(matches!(
        caddy(&directory.0).routing().await,
        Err(Failure::Disallowed { .. })
    ));
}

#[tokio::test]
async fn a_link_planted_at_the_configuration_is_replaced_and_never_written_through() {
    let directory = Directory::new("linked-configuration");
    let outside = Directory::new("linked-configuration-outside");
    let _ = std::fs::write(outside.0.join(CONFIGURATION), "theirs");
    let _ = std::os::unix::fs::symlink(
        outside.0.join(CONFIGURATION),
        directory.0.join(CONFIGURATION),
    );

    assert!(caddy(&directory.0).apply(&table()).await.is_ok());

    assert_eq!(outside.file(CONFIGURATION), "theirs");
    let held = std::fs::symlink_metadata(directory.0.join(CONFIGURATION));
    assert!(held.is_ok_and(|held| held.file_type().is_file()));
}

#[tokio::test]
async fn a_table_that_is_a_link_or_not_a_plain_file_is_refused_naming_it() {
    let directory = Directory::new("linked-table");
    let outside = Directory::new("linked-table-outside");
    let _ = std::fs::write(outside.0.join(TABLE), "{}");
    let _ = std::os::unix::fs::symlink(outside.0.join(TABLE), directory.0.join(TABLE));
    let unplain = Directory::new("unplain-table");
    let _ = std::fs::create_dir_all(unplain.0.join(TABLE));

    for at in [&directory, &unplain] {
        let refused = caddy(&at.0).routing().await;
        assert!(
            matches!(&refused, Err(Failure::Refused { detail, .. }) if detail.contains(TABLE)),
            "{refused:?}"
        );
    }
}

#[tokio::test]
async fn a_table_too_large_and_a_directory_that_is_none_are_refused_saying_so() {
    let large = Directory::new("large-table");
    let written = std::fs::File::create(large.0.join(TABLE))
        .and_then(|file| file.set_len(lemonfiber_adapter_kit::shared::LARGEST + 1));
    assert!(written.is_ok());
    let none = Directory::new("no-directory");
    let _ = std::fs::write(none.0.join("file"), "");

    for (at, said) in [
        (large.0.clone(), "routing.json is larger than 4194304 bytes"),
        (
            none.0.join("file"),
            "its configuration directory is a link or not a directory",
        ),
    ] {
        let refused = caddy(&at).routing().await;
        assert!(
            matches!(&refused, Err(Failure::Refused { detail, .. }) if detail == said),
            "{refused:?}"
        );
    }
}

#[tokio::test]
async fn every_refusal_of_a_table_says_what_it_refused() {
    let directory = Directory::new("refusals");
    let caddy = caddy(&directory.0);
    let route = |name: &str, host: &str, port: u16| Route {
        name: name.to_owned(),
        host: host.to_owned(),
        port,
        lan: None,
    };
    let mut twice = table();
    twice.routes.push(route("WATCH.home.example", "door", 8097));
    let mut unhosted = table();
    unhosted.routes = vec![route("watch.home.example", "door\n", 8096)];
    let mut unported = table();
    unported.routes = vec![route("watch.home.example", "door", 0)];
    let mut shared = table();
    shared.routes = vec![Route {
        lan: Some(8443),
        ..route("watch.home.example", "door", 8096)
    }];
    let mut outside = table();
    outside.tls = Tls::Files {
        certificate: "../../etc/shadow".to_owned(),
        key: "key.pem".to_owned(),
    };

    for (asked, said) in [
        (twice, "the name of two routes"),
        (unhosted, "not a DNS name or an IPv4 address"),
        (unported, "not a port a service answers on"),
        (
            shared,
            "a port two routes, or a route and Caddy itself, answer on",
        ),
        (outside, "no plain file beneath"),
    ] {
        let refused = caddy.apply(&asked).await;
        assert!(
            matches!(&refused, Err(Failure::Refused { detail, .. })
                if detail.contains(said) && !detail.contains("shadow")),
            "{refused:?}"
        );
    }
    assert!(directory.file(CONFIGURATION).is_empty());
}

/// Another table than [`table`], as a service added leaves it.
fn grown() -> Routing {
    let mut grown = table();
    grown.tls = Tls::Files {
        certificate: "home.pem".to_owned(),
        key: "home.key".to_owned(),
    };
    grown.routes.push(Route {
        name: "listen.home.example".to_owned(),
        host: "records".to_owned(),
        port: 4533,
        lan: None,
    });
    grown
}

/// The record and the configuration in a directory, each none where it is not there.
type Files = (Option<String>, Option<String>);

fn files(directory: &Directory) -> Files {
    let read = |name: &str| std::fs::read_to_string(directory.0.join(name)).ok();
    (read(TABLE), read(CONFIGURATION))
}

fn put(directory: &Directory, (record, configuration): &Files) {
    for (name, held) in [(TABLE, record), (CONFIGURATION, configuration)] {
        let at = directory.0.join(name);
        let _ = match held {
            Some(held) => std::fs::write(at, held),
            None => std::fs::remove_file(at),
        };
    }
}

fn shipped() -> Option<String> {
    std::str::from_utf8(SHIPPED).ok().map(str::to_owned)
}

/// Every state lemonfiber itself leaves the files in with [`grown`] written last, and what
/// each answers from a Caddy that runs what is there: the write of it over [`table`] cut off before the first file, between the
/// two and after the second, the plugin removed and installed again, and the configuration
/// gone.
async fn own_states(directory: &Directory) -> Vec<(Files, Routing)> {
    put(directory, &(None, shipped()));
    let caddy = caddy(&directory.0);
    assert!(caddy.apply(&table()).await.is_ok());
    let old = files(directory);
    assert!(caddy.apply(&grown()).await.is_ok());
    let new = files(directory);
    let unfinished = unrouted(grown().tls);
    vec![
        (old.clone(), table()),
        ((new.0.clone(), old.1), table()),
        (new.clone(), grown()),
        ((new.0.clone(), shipped()), unfinished.clone()),
        ((new.0, None), unfinished),
    ]
}

fn refused_as<T>(answered: &Result<T, Failure>, said: &str) -> bool {
    matches!(answered, Err(Failure::Disallowed { detail, .. }) if detail.starts_with(said))
}

#[tokio::test]
async fn every_state_lemonfiber_leaves_the_files_in_takes_the_next_table_whole() {
    let directory = Directory::new("own-states");
    let caddy = caddy(&directory.0);

    for (left, answers) in own_states(&directory).await {
        for next in [table(), grown(), unrouted(Tls::Automatic)] {
            put(&directory, &left);
            let _ = std::fs::write(directory.0.join(format!(".{TABLE}.writing")), "{\"table\":");
            assert_eq!(caddy.routing().await.ok().as_ref(), Some(&answers));
            assert!(matches!(caddy.apply(&next).await, Ok(Applied::OnRestart)));
            assert_eq!(caddy.routing().await.ok(), Some(next));
        }
    }
}

#[tokio::test]
async fn a_reload_finishes_the_table_written_last() {
    let directory = Directory::new("reload-finishes");
    let caddy = caddy(&directory.0);

    for (left, _) in own_states(&directory).await.into_iter().skip(1) {
        put(&directory, &left);
        assert!(matches!(caddy.reload().await, Ok(Applied::OnRestart)));
        assert_eq!(caddy.routing().await.ok(), Some(grown()));
    }
}

#[tokio::test]
async fn a_first_write_cut_off_is_finished_by_the_next() {
    let directory = Directory::new("first-cut-off");
    let caddy = caddy(&directory.0);
    let before = "{\"apps\":{}}".to_owned();
    put(&directory, &(None, Some(before.clone())));
    assert!(caddy.apply(&table()).await.is_ok());
    let record = files(&directory).0;

    for next in [grown(), table()] {
        put(&directory, &(record.clone(), Some(before.clone())));
        assert_eq!(caddy.routing().await.ok(), Some(unrouted(Tls::Automatic)));
        assert!(caddy.apply(&next).await.is_ok());
        assert_eq!(caddy.routing().await.ok(), Some(next));
    }
}

#[tokio::test]
async fn a_write_cut_off_over_one_cut_off_is_finished_by_the_next() {
    let directory = Directory::new("cut-off-twice");
    let caddy = caddy(&directory.0);
    assert!(caddy.apply(&table()).await.is_ok());
    let held = files(&directory).1;

    for next in [grown(), unrouted(Tls::Automatic), grown()] {
        assert!(caddy.apply(&next).await.is_ok());
        assert_eq!(caddy.routing().await.ok(), Some(next));
        let record = files(&directory).0;
        put(&directory, &(record, held.clone()));
        assert_eq!(caddy.routing().await.ok(), Some(table()));
    }
}

#[tokio::test]
async fn a_file_changed_by_hand_is_refused_in_every_state_and_the_way_on_works() {
    let directory = Directory::new("states-edited");
    let caddy = caddy(&directory.0);
    let edited = |held: &Option<String>| held.as_ref().map(|held| format!("{held} "));

    for (left, _) in own_states(&directory).await {
        let record = left.0.as_ref().map(|held| held.replace("door", "theirs"));
        assert_ne!(record, left.0);
        let edits = [
            ((record, left.1.clone()), UNREAD),
            ((left.0.clone(), edited(&left.1)), CHANGED),
            ((left.0.clone(), Some("{}".to_owned())), CHANGED),
            ((Some("{}".to_owned()), left.1.clone()), UNREAD),
        ];
        for (changed, said) in edits.into_iter().filter(|(changed, _)| *changed != left) {
            put(&directory, &changed);

            assert!(refused_as(&caddy.routing().await, said));
            assert!(refused_as(&caddy.apply(&grown()).await, said));
            assert!(refused_as(&caddy.reload().await, said));
            assert_eq!(files(&directory), changed);

            put(&directory, &(None, changed.1));
            assert_eq!(caddy.routing().await.ok(), Some(unrouted(Tls::Automatic)));
            assert!(caddy.apply(&grown()).await.is_ok());
            assert_eq!(caddy.routing().await.ok(), Some(grown()));
        }
    }
}

#[tokio::test]
async fn what_an_adapter_rendering_it_otherwise_wrote_is_written_again() {
    let directory = Directory::new("rendered-otherwise");
    let caddy = caddy(&directory.0);
    let otherwise = "{\"apps\":{}}";
    let record = Record::of(grown(), otherwise.as_bytes(), None);
    let record = serde_json::to_string(&record).ok();
    put(&directory, &(record, Some(otherwise.to_owned())));

    assert_eq!(caddy.routing().await.ok(), Some(unrouted(grown().tls)));
    assert!(caddy.apply(&grown()).await.is_ok());
    assert_eq!(caddy.routing().await.ok(), Some(grown()));
}

/// What the adapter at `directory` says of the changed file, where it says so.
async fn told(caddy: &Caddy) -> String {
    match caddy.routing().await {
        Err(Failure::Disallowed { detail, .. }) => detail,
        _ => String::new(),
    }
}

/// Whether the command `said` ends in, run in the stack directory `stack`, went through.
fn ran(stack: &Directory, said: &str) -> bool {
    let command = said.rsplit('`').nth(1).unwrap_or_default();
    assert!(command.starts_with("mkdir "), "{said}");
    std::process::Command::new("sh")
        .args(["-c", command])
        .current_dir(&stack.0)
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|ended| ended.success())
}

/// The way on, taken as it is said, in a stack directory where either file was changed: the
/// routes are written again, what somebody wrote is kept, and Caddy has a configuration all
/// the while. The same command again moves nothing, and the next change is told another place.
#[tokio::test]
async fn the_way_on_writes_the_routes_again_and_keeps_what_somebody_wrote() {
    let theirs = "{\"apps\": {\"theirs\": {}}}";
    for (name, changed, said) in [
        ("aside-configuration", CONFIGURATION, CHANGED),
        ("aside-record", TABLE, UNREAD),
    ] {
        let stack = Directory::new(name);
        let directory = stack.0.join("config").join("caddy");
        assert!(std::fs::create_dir_all(&directory).is_ok());
        let caddy = caddy(&directory);
        for kept in ["mine", "mine-2"] {
            assert!(caddy.apply(&table()).await.is_ok());
            assert!(std::fs::write(directory.join(changed), format!("{theirs}{kept}")).is_ok());
            let told = told(&caddy).await;
            assert!(told.starts_with(said), "{told}");

            assert!(ran(&stack, &told), "{told}");
            assert!(directory.join(CONFIGURATION).is_file());
            assert!(!ran(&stack, &told), "a second time moves nothing: {told}");

            assert!(caddy.apply(&grown()).await.is_ok());
            assert_eq!(caddy.routing().await.ok(), Some(grown()));
            let held = std::fs::read_to_string(directory.join(kept).join(changed));
            assert_eq!(held.ok(), Some(format!("{theirs}{kept}")));
        }
    }
}

/// Where only the record is there, the way on names it alone and goes through.
#[tokio::test]
async fn the_way_on_names_only_the_files_that_are_there() {
    let stack = Directory::new("aside-alone");
    let directory = stack.0.join("config").join("caddy");
    assert!(std::fs::create_dir_all(&directory).is_ok());
    assert!(std::fs::write(directory.join(TABLE), "theirs").is_ok());
    let caddy = caddy(&directory);

    let told = told(&caddy).await;
    assert!(!told.contains(CONFIGURATION), "{told}");
    assert!(ran(&stack, &told), "{told}");

    assert!(caddy.apply(&table()).await.is_ok());
    let held = std::fs::read_to_string(directory.join("mine").join(TABLE));
    assert_eq!(held.ok().as_deref(), Some("theirs"));
}
