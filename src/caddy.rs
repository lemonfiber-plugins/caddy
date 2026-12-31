//! Caddy, told the routing table it serves by the configuration it reads when it starts.
//!
//! The adapter writes Caddy's JSON configuration, and the table it was written from
//! beside it, into Caddy's configuration directory, which it shares and Caddy only
//! reads. Caddy takes a table once it starts again, so `apply` and `reload` answer that
//! it is in force on a restart, which the core then makes.
//!
//! `routing` answers the table Caddy runs, which Caddy states itself: where a restart did
//! not come through that is the one before, so the core applies the one it wants again. A
//! Caddy that does not answer is unavailable. It answers no route where none was written,
//! where Caddy started with a configuration that states no table, and where it runs the
//! table last written by a configuration other than the one there now, so the core applies
//! the table again. A configuration changed by hand is answered `disallowed` and never
//! written over.

pub mod config;
pub mod stating;
pub mod written;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use lemonfiber_adapter_kit::endpoint::Endpoint;
use lemonfiber_adapter_kit::guarding::{own, sentence, Part};
use lemonfiber_adapter_kit::shared::{Shared, SharedName, Unshared, LARGEST};
use lemonfiber_ports::http::{Http, Method, Request};
use lemonfiber_ports::service::{Applied, Failure, Proxying, Routing, Tls};
use serde_json::Value;

use self::config::Refused;
use self::stating::{Stated, Token};
use self::written::Record;

/// What a failure names Caddy as.
pub const SERVICE: &str = "Caddy";

/// The file Caddy reads its configuration from, in its configuration directory.
pub const CONFIGURATION: &str = "caddy.json";

/// The mode every file is written with: Caddy reads it, and only the adapter writes it.
const MODE: u32 = 0o644;

/// The table the configuration was written from, beside it.
pub const TABLE: &str = "routing.json";

/// The configuration the plugin ships, which Caddy starts from once it is installed.
pub const SHIPPED: &[u8] = include_bytes!("../config/caddy/caddy.json");

/// What is said of a configuration changed by hand. The names are those the operator sees,
/// beneath lemonfiber's stack directory.
pub const CHANGED: &str = "config/caddy/caddy.json was changed by something other than \
    lemonfiber, so lemonfiber changes no routes.";

/// What is said of a record that was changed, or that this adapter did not write.
pub const UNREAD: &str = "config/caddy/routing.json is not as lemonfiber writes it, so \
    lemonfiber changes no routes.";

/// The directory beside the configuration that somebody's files are kept in, numbered where
/// one of that name is there.
const KEPT: &str = "mine";

/// What copies the configuration to the directory named after it.
const COPYING: &str = " && cp config/caddy/caddy.json config/caddy/";

/// What moves the record to the directory named after it.
const MOVING: &str = " && mv config/caddy/routing.json config/caddy/";

/// One Caddy, told what to serve through its configuration directory.
pub struct Caddy {
    directory: PathBuf,
    serving: Endpoint,
    stating: Arc<dyn Http>,
    token: Token,
}

impl Caddy {
    /// The Caddy whose configuration directory is shared at `directory`, serving plain
    /// HTTP at `serving` and asked over `stating` for the table it runs, to `token`.
    #[must_use]
    pub fn at(
        directory: &Path,
        serving: Endpoint,
        (stating, token): (Arc<dyn Http>, Token),
    ) -> Self {
        Self {
            directory: directory.to_path_buf(),
            serving,
            stating,
            token,
        }
    }

    /// Whether Caddy's configuration directory is there to write and Caddy answers plain
    /// HTTP, whatever it answers.
    pub async fn answers(&self) -> bool {
        let held = tokio::fs::metadata(&self.directory)
            .await
            .is_ok_and(|held| held.is_dir());
        held && self.serving.send(&get(self.serving.url("/"))).await.is_ok()
    }

    /// What the configuration Caddy started with says of itself, or none where it says
    /// nothing: only a port no connection is made to says so, not one that takes the
    /// connection and is slow to answer or breaks off.
    async fn running(&self) -> Result<Option<Stated>, Failure> {
        lemonfiber_adapter_kit::presented(self.token.secret());
        self.serving.send(&get(self.serving.url("/"))).await?;
        let mut asked = get(format!("{}{}", crate::adapter::STATING, stating::PATH));
        asked
            .headers
            .push(("Authorization".to_owned(), self.token.header()));
        match self.stating.send(&asked).await {
            Ok(answered) => Ok(Stated::read(&answered.body)),
            Err(why) if why.connected => Err(unavailable()),
            Err(_) => Ok(None),
        }
    }

    /// The configuration Caddy loads to serve `table` and to state it, as it is written.
    fn rendered(&self, table: &Routing) -> Result<Vec<u8>, Failure> {
        let mut configuration = configured(table)?;
        let stated = Stated::of(table, &configuration).server(&self.token);
        if let Some(servers) = configuration
            .pointer_mut("/apps/http/servers")
            .and_then(Value::as_object_mut)
        {
            servers.insert(stating::SERVER.to_owned(), stated);
        }
        Ok(serde_json::to_vec_pretty(&configuration).unwrap_or_default())
    }

    /// What `file` holds, or none where it is not there.
    async fn read(&self, file: &'static str) -> Result<Option<Vec<u8>>, Failure> {
        Shared::at(&self.directory)
            .read(&SharedName::new(file).map_err(|why| unshared(file, &why))?)
            .await
            .map_err(|why| unshared(file, &why))
    }

    /// Write `contents` to `file` in Caddy's configuration directory, in one step.
    async fn put(&self, file: &'static str, contents: Vec<u8>) -> Result<(), Failure> {
        Shared::at(&self.directory)
            .write(
                &SharedName::new(file).map_err(|why| unshared(file, &why))?,
                contents,
                MODE,
            )
            .await
            .map_err(|why| unshared(file, &why))
    }

    /// How far the table last written stands in Caddy's configuration directory.
    async fn standing(&self) -> Result<Standing, Failure> {
        let Some(bytes) = self.read(TABLE).await? else {
            return Ok(Standing::Unwritten);
        };
        let Some(record) = Record::read(&bytes) else {
            return Err(self.theirs(UNREAD).await);
        };
        let Some(held) = self.read(CONFIGURATION).await? else {
            return Ok(Standing::Unfinished(record.table()));
        };
        let wrote = record.wrote(&held);
        if !(wrote || record.replaces(&held) || held == SHIPPED) {
            return Err(self.theirs(CHANGED).await);
        }
        let table = record.table();
        Ok(
            if wrote && self.rendered(&table).is_ok_and(|now| now == held) {
                Standing::Written(table)
            } else {
                Standing::Unfinished(table)
            },
        )
    }

    /// A file somebody changed, which the adapter never reads as its own or writes over: `what`
    /// is said of it, and the command that has lemonfiber write the routes again and keeps
    /// what somebody wrote. Caddy's configuration is copied and not moved, so a Caddy that
    /// starts before the routes are written still has one.
    async fn theirs(&self, what: &'static str) -> Failure {
        let mut kept = vec![Part::Own(KEPT)];
        let mut name = KEPT.to_owned();
        for next in 2_u32.. {
            if !self.holds(&name).await {
                break;
            }
            name = format!("{KEPT}-{next}");
            kept = vec![Part::Own(KEPT), Part::Own("-"), Part::Number(next.into())];
        }
        let mut said = vec![
            Part::Own(what),
            Part::Own(
                " To keep your change, leave it. To have lemonfiber write the routes again and \
                 keep your files in config/caddy/",
            ),
        ];
        said.extend(&kept);
        said.push(Part::Own(
            ", run this in lemonfiber's stack directory, and then `lemonfiber seed`: `mkdir \
             config/caddy/",
        ));
        said.extend(&kept);
        if self.holds(CONFIGURATION).await {
            said.push(Part::Own(COPYING));
            said.extend(&kept);
            said.push(Part::Own("/"));
        }
        said.push(Part::Own(MOVING));
        said.extend(&kept);
        said.push(Part::Own("/`."));
        Failure::Disallowed {
            service: SERVICE.to_owned(),
            detail: sentence(&said),
        }
    }

    /// Whether anything is there under `name` in Caddy's configuration directory.
    async fn holds(&self, name: &str) -> bool {
        tokio::fs::symlink_metadata(self.directory.join(name))
            .await
            .is_ok()
    }

    /// The configuration a write replaces, or none where there is no plain file there.
    async fn replaced(&self) -> Result<Option<Vec<u8>>, Failure> {
        match self.read(CONFIGURATION).await {
            Err(Failure::Refused { .. }) => Ok(None),
            read => read,
        }
    }
}

/// How far a table stands in Caddy's configuration directory.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Standing {
    /// None was written.
    Unwritten,
    /// This one, whole.
    Written(Routing),
    /// This one was written last, and the configuration there is lemonfiber's own but not
    /// the one of it.
    Unfinished(Routing),
}

/// The table answering no name, its certificates held as `tls` says.
fn unrouted(tls: Tls) -> Routing {
    Routing {
        tls,
        routes: Vec::new(),
    }
}

/// The configuration Caddy loads to serve `table`, before it states it.
fn configured(table: &Routing) -> Result<Value, Failure> {
    config::rendered(table).map_err(|why| refused(said(&why)))
}

/// A plain `GET` of `url`.
fn get(url: String) -> Request {
    Request {
        method: Method::Get,
        url,
        headers: Vec::new(),
        body: None,
        pinned: None,
        deadline: None,
    }
}

#[async_trait]
impl Proxying for Caddy {
    async fn apply(&self, table: &Routing) -> Result<Applied, Failure> {
        let configuration = self.rendered(table)?;
        self.standing().await?;
        let replaced = self.replaced().await?;
        let record = Record::of(table.clone(), &configuration, replaced.as_deref());
        self.put(TABLE, serde_json::to_vec(&record).unwrap_or_default())
            .await?;
        self.put(CONFIGURATION, configuration).await?;
        match self.standing().await? {
            Standing::Written(written) if &written == table => Ok(Applied::OnRestart),
            _ => Err(refused(own("the table written reads back as another"))),
        }
    }

    async fn routing(&self) -> Result<Routing, Failure> {
        let (table, whole) = match self.standing().await? {
            Standing::Unwritten => return Ok(unrouted(Tls::Automatic)),
            Standing::Written(table) => (table, true),
            Standing::Unfinished(table) => (table, false),
        };
        let Some(running) = self.running().await? else {
            return Ok(unrouted(table.tls));
        };
        if running.table != table {
            return Ok(running.table);
        }
        let current = configured(&table).is_ok_and(|now| Stated::of(&table, &now) == running);
        Ok(if whole && current {
            table
        } else {
            unrouted(table.tls)
        })
    }

    async fn reload(&self) -> Result<Applied, Failure> {
        match self.standing().await? {
            Standing::Unwritten | Standing::Written(_) => Ok(Applied::OnRestart),
            Standing::Unfinished(table) => self.apply(&table).await,
        }
    }
}

/// What a refusal of the table says.
fn said(why: &Refused) -> String {
    match why {
        Refused::Outside => sentence(&[Part::Own(
            "its certificate or key is named as no plain file beneath the proxy's \
             configuration directory",
        )]),
        Refused::Unnamed(name) => {
            sentence(&[Part::Asked(name), Part::Own(" is not a plain DNS name")])
        }
        Refused::Twice(name) => {
            sentence(&[Part::Asked(name), Part::Own(" is the name of two routes")])
        }
        Refused::Unhosted(host) => sentence(&[
            Part::Asked(host),
            Part::Own(" is not a DNS name or an IPv4 address"),
        ]),
        Refused::Unported(port) => sentence(&[
            Part::Number(u64::from(*port)),
            Part::Own(" is not a port a service answers on"),
        ]),
        Refused::Shared(port) => sentence(&[
            Part::Number(u64::from(*port)),
            Part::Own(" is a port two routes, or a route and Caddy itself, answer on"),
        ]),
    }
}

/// Caddy not answering.
fn unavailable() -> Failure {
    Failure::Unavailable {
        service: SERVICE.to_owned(),
    }
}

/// A refusal saying `detail`.
fn refused(detail: String) -> Failure {
    Failure::Refused {
        service: SERVICE.to_owned(),
        detail,
    }
}

/// `file` in Caddy's configuration directory that could not be reached: one that is a link, not
/// plain or too large is refused by its name, so is a directory that is none, and one that is
/// not there to read or write leaves Caddy unavailable.
fn unshared(file: &'static str, why: &Unshared) -> Failure {
    let said: &[Part<'_>] = match why {
        Unshared::Failed(..) => return unavailable(),
        Unshared::Large(_) => &[
            Part::Own(file),
            Part::Own(" is larger than "),
            Part::Number(LARGEST),
            Part::Own(" bytes"),
        ],
        Unshared::Linked(name) if name.starts_with(file) => {
            &[Part::Own(file), Part::Own(" is a link or not a plain file")]
        }
        Unshared::Linked(_) | Unshared::Named(_) => &[Part::Own(
            "its configuration directory is a link or not a directory",
        )],
    };
    refused(sentence(said))
}

#[cfg(test)]
pub(crate) mod tests;
