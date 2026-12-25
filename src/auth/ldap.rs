//! LDAP: look the person up, then bind as them.
//!
//! 1. An empty password never leaves here. A directory answers a bind without
//!    one with success and an anonymous session (RFC 4513 §5.1.2), which would
//!    sign anybody in as anybody.
//! 2. As the search account, or anonymously, find the one entry the filter
//!    names. What was typed is escaped (RFC 4515), and none or two is no.
//! 3. On a connection of its own, bind as that entry with the password.
//!
//! TLS, checked, always: `ldaps://`, or `ldap://` which must switch with
//! StartTLS before anything is sent. Plaintext takes a setting of its own.

use std::sync::Arc;
use std::time::Duration;

use ldap3::{
    ldap_escape, Ldap, LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions,
};

use super::{Groups, Person};
use crate::db::identities::ExternalId;

pub const KIND: &str = "ldap";
/// The one directory's `provider_id`. Not its address, which may change
/// without the people in it changing.
pub const ID: &str = "ldap";

const CONNECT: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(5);
/// Everything together, whatever the directory does in between.
const TOTAL: Duration = Duration::from_secs(15);

const INVALID_CREDENTIALS: u32 = 49;
const NO_SUCH_OBJECT: u32 = 32;
const SIZE_LIMIT: u32 = 4;

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub url: String,
    pub plaintext: bool,
    pub ca_file: Option<String>,
    pub bind_dn: Option<String>,
    pub bind_password: Option<String>,
    pub base_dn: String,
    pub user_filter: String,
    pub uuid_attribute: String,
    pub username_attribute: String,
    pub display_name_attribute: String,
    pub email_attribute: String,
    pub group_filter: Option<String>,
    pub group_base_dn: Option<String>,
    pub groups: Groups,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fail {
    /// No such person, or not their password. Which one is never said.
    Credentials,
    /// The directory, or the settings for it. For the log and an admin's test.
    Directory(String),
}

fn broken(what: &str) -> impl Fn(ldap3::LdapError) -> Fail + '_ {
    move |e| Fail::Directory(format!("{what}: {e}"))
}

/// `filter` with `{name}` as a value in it, which nothing typed can get out of.
fn fill(filter: &str, name: &str, value: &str) -> String {
    filter.replace(name, &ldap_escape(value))
}

/// The same name, however it was spaced and capitalised.
fn normal_dn(dn: &str) -> String {
    dn.split(',')
        .map(|part| match part.split_once('=') {
            Some((k, v)) => format!("{}={}", k.trim(), v.trim()),
            None => part.trim().to_string(),
        })
        .collect::<Vec<_>>()
        .join(",")
        .to_lowercase()
}

/// An entry's values for an attribute, whatever case the directory answers in.
/// Bytes: `objectGUID` is sixteen of them, which are text only by accident.
fn values(e: &SearchEntry, name: &str) -> Vec<Vec<u8>> {
    let text = e.attrs.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name));
    let bytes = e.bin_attrs.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name));
    text.flat_map(|(_, v)| v.iter().map(|s| s.as_bytes().to_vec()))
        .chain(bytes.flat_map(|(_, v)| v.iter().cloned()))
        .collect()
}

fn text(e: &SearchEntry, name: &str) -> Option<String> {
    let v = values(e, name).into_iter().next()?;
    String::from_utf8(v).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

impl Config {
    /// What identifies this entry for good.
    fn subject(&self, e: &SearchEntry) -> Result<String, Fail> {
        if self.uuid_attribute.eq_ignore_ascii_case("dn") {
            return Ok(normal_dn(&e.dn));
        }
        let mut found = values(e, &self.uuid_attribute);
        let (Some(v), true) = (found.pop(), found.is_empty()) else {
            return Err(Fail::Directory(format!(
                "The entry doesn't have exactly one {}. Set ldap.uuid-attribute to one this \
                 directory has, and let the search account read it",
                self.uuid_attribute
            )));
        };
        let id = if self.uuid_attribute.eq_ignore_ascii_case("objectGUID") {
            hex::encode(v)
        } else {
            match String::from_utf8(v) {
                Ok(s) => s.trim().to_lowercase(),
                Err(e) => hex::encode(e.into_bytes()),
            }
        };
        if id.is_empty() {
            return Err(Fail::Directory(format!("The entry's {} is empty", self.uuid_attribute)));
        }
        Ok(id)
    }

    /// The settings a connection is made with; refused rather than plaintext.
    fn connection(&self) -> Result<LdapConnSettings, Fail> {
        let url = reqwest::Url::parse(&self.url)
            .map_err(|e| Fail::Directory(format!("ldap.url isn't an address: {e}")))?;
        if !matches!(url.scheme(), "ldap" | "ldaps") || url.host_str().is_none_or(str::is_empty) {
            return Err(Fail::Directory("ldap.url starts with ldaps:// or ldap://".into()));
        }
        let settings = LdapConnSettings::new().set_conn_timeout(CONNECT);
        if url.scheme() == "ldap" && self.plaintext {
            return Ok(settings);
        }
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if let Some(path) = &self.ca_file {
            for der in super::certificates(path).map_err(Fail::Directory)? {
                roots.add(der).map_err(|e| Fail::Directory(format!("{path}: {e}")))?;
            }
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| Fail::Directory(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(settings.set_config(Arc::new(tls)).set_starttls(url.scheme() == "ldap"))
    }

    async fn connect(&self) -> Result<Ldap, Fail> {
        let (conn, mut ldap) = LdapConnAsync::with_settings(self.connection()?, &self.url)
            .await
            .map_err(broken("The directory can't be reached safely"))?;
        // Ends when the handle is dropped.
        tokio::spawn(async move {
            if let Err(e) = conn.drive().await {
                tracing::debug!("LDAP connection: {e}");
            }
        });
        ldap.with_timeout(ANSWER);
        Ok(ldap)
    }

    /// A connection that may search.
    async fn searcher(&self) -> Result<Ldap, Fail> {
        let mut ldap = self.connect().await?;
        if let Some(dn) = &self.bind_dn {
            // Without one the directory would answer as if to nobody, and the
            // search would then find less than it should, silently.
            let password = self.bind_password.as_deref().ok_or_else(|| {
                Fail::Directory("The search account has no password (ldap.bind-password)".into())
            })?;
            ldap.with_timeout(ANSWER);
            ldap.simple_bind(dn, password)
                .await
                .and_then(|r| r.success())
                .map_err(broken("The search account isn't let in"))?;
        }
        Ok(ldap)
    }

    /// The one entry `username` names.
    async fn find(&self, ldap: &mut Ldap, username: &str) -> Result<Option<SearchEntry>, Fail> {
        let filter = fill(&self.user_filter, "{username}", username);
        // `memberOf` and `entryUUID` are only sent when asked for by name.
        let wanted = [
            self.uuid_attribute.as_str(),
            &self.username_attribute,
            &self.display_name_attribute,
            &self.email_attribute,
            "memberOf",
        ];
        let wanted: Vec<&str> =
            wanted.into_iter().filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("dn")).collect();
        ldap.with_timeout(ANSWER);
        ldap.with_search_options(SearchOptions::new().sizelimit(2).timelimit(5));
        let found = ldap
            .search(&self.base_dn, Scope::Subtree, &filter, wanted)
            .await
            .map_err(broken("The search failed"))?;
        let (mut entries, result) = (found.0, found.1);
        let too_many = result.rc == SIZE_LIMIT || entries.len() > 1;
        if too_many {
            tracing::warn!("🔑 ldap.user-filter finds more than one entry for a name; refused");
            return Ok(None);
        }
        match result.rc {
            0 => Ok(entries.pop().map(SearchEntry::construct)),
            NO_SUCH_OBJECT => {
                Err(Fail::Directory(format!("{} isn't in the directory", self.base_dn)))
            }
            _ => Err(Fail::Directory(format!("The search failed: {result}"))),
        }
    }

    async fn groups_of(
        &self,
        ldap: &mut Ldap,
        e: &SearchEntry,
        username: Option<&str>,
    ) -> Result<Vec<String>, Fail> {
        let Some(filter) = &self.group_filter else {
            return Ok(values(e, "memberOf")
                .into_iter()
                .filter_map(|v| String::from_utf8(v).ok())
                .collect());
        };
        let filter = fill(filter, "{dn}", &e.dn);
        let filter = fill(&filter, "{username}", username.unwrap_or_default());
        let base = self.group_base_dn.as_deref().unwrap_or(&self.base_dn);
        ldap.with_timeout(ANSWER);
        ldap.with_search_options(SearchOptions::new().timelimit(5));
        let (entries, _) = ldap
            .search(base, Scope::Subtree, &filter, vec!["cn"])
            .await
            .and_then(|r| r.success())
            .map_err(broken("The groups can't be read"))?;
        Ok(entries
            .into_iter()
            .map(SearchEntry::construct)
            .flat_map(|g| text(&g, "cn").into_iter().chain([g.dn]))
            .collect())
    }

    async fn look(&self, username: &str, password: &str) -> Result<Person, Fail> {
        let mut ldap = self.searcher().await?;
        let Some(entry) = self.find(&mut ldap, username).await? else {
            return Err(Fail::Credentials);
        };
        // An entry with no name can't be bound as: that would be anonymous.
        if entry.dn.is_empty() {
            return Err(Fail::Credentials);
        }
        let mut theirs = self.connect().await?;
        let answer = theirs
            .simple_bind(&entry.dn, password)
            .await
            .map_err(broken("The password can't be checked"))?;
        let _ = theirs.unbind().await;
        if answer.rc != 0 {
            if answer.rc != INVALID_CREDENTIALS {
                tracing::warn!("🔑 The directory refused a sign-in: {answer}");
            }
            return Err(Fail::Credentials);
        }

        let name = text(&entry, &self.username_attribute);
        let groups = self.groups_of(&mut ldap, &entry, name.as_deref()).await?;
        let _ = ldap.unbind().await;
        Ok(Person {
            id: ExternalId {
                provider_type: KIND,
                provider_id: ID.into(),
                subject: self.subject(&entry)?,
                username: name.or_else(|| Some(username.to_string())),
                email: text(&entry, &self.email_attribute),
                // Directories let people edit their own, so it proves nothing.
                email_verified: false,
            },
            display_name: text(&entry, &self.display_name_attribute),
            groups: Some(groups),
        })
    }

    /// Who has this name and password.
    pub async fn sign_in(&self, username: &str, password: &str) -> Result<Person, Fail> {
        let username = username.trim();
        if password.is_empty() || username.is_empty() || username.len() > 256 {
            return Err(Fail::Credentials);
        }
        let (me, username, password) = (self.clone(), username.to_string(), password.to_string());
        // A task of its own: the crate panics on an answer it can't parse, and
        // that must cost this sign-in and not the connection it came on.
        let work = tokio::spawn(async move { me.look(&username, &password).await });
        let stop = work.abort_handle();
        match tokio::time::timeout(TOTAL, work).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(Fail::Directory("The directory's answer can't be read".into())),
            Err(_) => {
                stop.abort();
                Err(Fail::Directory("The directory took too long".into()))
            }
        }
    }

    /// For an admin's test: connect, bind as the search account, and look for
    /// `username` if one is given. No password is asked for or checked.
    pub async fn test(&self, username: Option<&str>) -> Result<String, Fail> {
        let work = async {
            let mut ldap = self.searcher().await?;
            // Nobody has this name, which still proves the base and filter.
            let who = username.map(str::trim).filter(|u| !u.is_empty());
            let entry = self.find(&mut ldap, who.unwrap_or("tapedeck-connection-test")).await?;
            let Some(name) = who else {
                return Ok("The directory answers, and the search works.".to_string());
            };
            let Some(entry) = entry else {
                return Err(Fail::Directory(format!(
                    "The directory answers, and {name:?} isn't exactly one entry."
                )));
            };
            self.subject(&entry)?;
            let known_as = text(&entry, &self.username_attribute);
            let groups = self.groups_of(&mut ldap, &entry, known_as.as_deref()).await?;
            let names: Vec<&str> =
                groups.iter().map(|g| super::short_name(g).unwrap_or(g)).collect();
            Ok(format!(
                "Found {}. Groups: {}.",
                entry.dn,
                if names.is_empty() { "none".into() } else { names.join(", ") }
            ))
        };
        tokio::time::timeout(TOTAL, work)
            .await
            .unwrap_or_else(|_| Err(Fail::Directory("The directory took too long".into())))
    }
}
