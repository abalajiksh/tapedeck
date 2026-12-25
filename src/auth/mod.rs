//! Signing in through an OpenID Connect provider or an LDAP directory (#96).
//!
//! [`oidc`] and [`ldap`] each find out *who somebody is*; this file decides
//! what that is worth here: whether they get in, which account is theirs, and
//! whether they are an admin. Neither provider can reach an account any other
//! way, so the rules are in one place:
//!
//! * An identity is a subject that never changes at one provider. A matching
//!   name is never a reason to give somebody an account.
//! * A person's own way to connect one is while signed in. Matching by email
//!   and making accounts are both off until the operator turns them on.
//! * Groups that were asked for and didn't come mean no, for getting in, and
//!   "leave it" for the role: a provider that forgets a claim must neither
//!   admit anybody nor take an admin's rights away.
//!
//! Settings are read from the files at each sign-in, so they apply at once.

pub mod ldap;
pub mod oidc;

use crate::config::fields::{field, Field};
use crate::config::file::parse_bool;
use crate::config::layers::{Layers, Sources, Val};
use crate::db::identities::{ExternalId, Linked};
use crate::db::Database;
use crate::models::AuthUser;

/// What the settings file says about signing in.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// As set. Ask [`Settings::members_use_passwords`] for what it means.
    disable_password_login: bool,
    pub allow_signup: bool,
    pub auto_link_by_verified_email: bool,
    pub oidc: Option<oidc::Config>,
    pub ldap: Option<ldap::Config>,
}

/// Who gets in, and who is an admin, by group.
#[derive(Debug, Clone, Default)]
pub struct Groups {
    pub allowed: Vec<String>,
    pub admin: Vec<String>,
}

struct Reader(Layers);
impl Reader {
    fn raw(&self, key: &str) -> (&'static Field, Option<Val>) {
        let f = field(key).expect("a setting in config::fields");
        (f, self.0.get(f).map(|(v, _)| v))
    }
    fn text(&self, key: &str) -> String {
        let (f, v) = self.raw(key);
        let v = v.map(|v| v.text().trim().to_string()).filter(|v| !v.is_empty());
        v.unwrap_or_else(|| f.default.to_string())
    }
    fn opt(&self, key: &str) -> Option<String> {
        Some(self.text(key)).filter(|v| !v.is_empty())
    }
    fn flag(&self, key: &str) -> bool {
        let (f, v) = self.raw(key);
        parse_bool(f, &v.map(|v| v.text()).unwrap_or_else(|| f.default.into()))
    }
    fn list(&self, key: &str) -> Vec<String> {
        let (f, v) = self.raw(key);
        v.unwrap_or_else(|| Val::One(f.default.into())).list()
    }
    fn groups(&self, provider: &str) -> Groups {
        Groups {
            allowed: self.list(&format!("{provider}.allowed-groups")),
            admin: self.list(&format!("{provider}.admin-groups")),
        }
    }
}

impl Settings {
    pub fn load(sources: &Sources) -> Self {
        let (layers, broken) = Layers::read_lenient(sources);
        if let Some(e) = broken {
            tracing::warn!("🔑 Sign-in settings: {e}");
        }
        let r = Reader(layers);
        let oidc = r.opt("oidc.issuer").zip(r.opt("oidc.client-id")).map(|(issuer, client_id)| {
            oidc::Config {
                issuer,
                client_id,
                client_secret: r.opt("oidc.client-secret"),
                id: r.text("oidc.id"),
                name: r.text("oidc.name"),
                scopes: r.list("oidc.scopes"),
                username_claim: r.text("oidc.username-claim"),
                display_name_claim: r.text("oidc.display-name-claim"),
                email_claim: r.text("oidc.email-claim"),
                groups_claim: r.text("oidc.groups-claim"),
                groups: r.groups("oidc"),
                ca_file: r.opt("oidc.ca-file"),
                logout: r.flag("oidc.logout"),
            }
        });
        let ldap =
            r.opt("ldap.url").zip(r.opt("ldap.base-dn")).map(|(url, base_dn)| ldap::Config {
                url,
                plaintext: r.flag("ldap.allow-insecure-plaintext"),
                ca_file: r.opt("ldap.ca-file"),
                bind_dn: r.opt("ldap.bind-dn"),
                bind_password: r.opt("ldap.bind-password"),
                base_dn,
                user_filter: r.text("ldap.user-filter"),
                uuid_attribute: r.text("ldap.uuid-attribute"),
                username_attribute: r.text("ldap.username-attribute"),
                display_name_attribute: r.text("ldap.display-name-attribute"),
                email_attribute: r.text("ldap.email-attribute"),
                group_filter: r.opt("ldap.group-filter"),
                group_base_dn: r.opt("ldap.group-base-dn"),
                groups: r.groups("ldap"),
            });
        Settings {
            disable_password_login: r.flag("auth.disable-password-login"),
            allow_signup: r.flag("auth.allow-signup"),
            auto_link_by_verified_email: r.flag("auth.auto-link-by-verified-email"),
            oidc,
            ldap,
        }
    }

    /// Whether a member may sign in with a Tapedeck password. Turning that off
    /// counts only while there is another way in; admins always may.
    pub fn members_use_passwords(&self) -> bool {
        !self.disable_password_login || (self.oidc.is_none() && self.ldap.is_none())
    }

    /// The provider an identity belongs to is still set up here.
    pub fn knows(&self, provider_type: &str, provider_id: &str) -> bool {
        match provider_type {
            oidc::KIND => self.oidc.as_ref().is_some_and(|c| c.issuer == provider_id),
            ldap::KIND => self.ldap.is_some(),
            _ => false,
        }
    }
}

/// What a provider said about somebody.
#[derive(Debug, Clone, Default)]
pub struct Person {
    pub id: ExternalId,
    pub display_name: Option<String>,
    /// `None`: the provider didn't say, which is not "in no groups".
    pub groups: Option<Vec<String>>,
}

/// Why somebody a provider vouched for doesn't get in.
#[derive(Debug)]
pub enum Refused {
    /// Not in an allowed group, or the provider sent no groups to look at.
    Group,
    /// Nobody here has this identity, and accounts aren't made for new people.
    NoAccount,
    Disabled,
    /// Connecting it: another account has it.
    Taken,
    /// The instance has not been set up yet.
    NotSetUp,
    Db(sqlx::Error),
}
impl From<sqlx::Error> for Refused {
    fn from(e: sqlx::Error) -> Self {
        Refused::Db(e)
    }
}

impl Refused {
    /// The word a redirect carries and the web UI words.
    pub fn code(&self) -> &'static str {
        match self {
            Refused::Group => "group",
            Refused::NoAccount => "no_account",
            Refused::Disabled => "disabled",
            Refused::Taken => "taken",
            Refused::NotSetUp => "not_set_up",
            Refused::Db(_) => "failed",
        }
    }
    pub fn message(&self) -> &'static str {
        match self {
            Refused::Group => "You're not in a group that may use this Tapedeck.",
            Refused::NoAccount => {
                "Nobody here has that account connected. Sign in with your Tapedeck password and \
                 connect it in Settings, or ask an admin."
            }
            Refused::Disabled => "This account is disabled.",
            Refused::Taken => "Another Tapedeck account is already connected to it.",
            Refused::NotSetUp => "This Tapedeck has no admin yet. Set it up first.",
            Refused::Db(_) => "Something went wrong here. Try again.",
        }
    }
}

/// `cn=Admins,ou=groups,…` is also the group `Admins`.
fn short_name(group: &str) -> Option<&str> {
    let (attribute, rest) = group.split_once('=')?;
    if !["cn", "ou", "uid"].iter().any(|a| attribute.trim().eq_ignore_ascii_case(a)) {
        return None;
    }
    Some(rest.split(',').next().unwrap_or(rest).trim())
}

/// Somebody in `have` is in one of `want`. Names are compared without case, as
/// directories do.
fn in_one_of(have: &[String], want: &[String]) -> bool {
    have.iter().any(|h| {
        want.iter().any(|w| {
            let w = w.trim();
            h.trim().eq_ignore_ascii_case(w)
                || short_name(h).is_some_and(|s| s.eq_ignore_ascii_case(w))
        })
    })
}

/// A name for a new account out of what the provider calls them: lowercase,
/// letters, digits, `.`, `_` and `-`, without the domain of an address.
fn username_from(person: &Person) -> String {
    let said = person.id.username.as_deref().or(person.id.email.as_deref()).unwrap_or_default();
    let local = said.split('@').next().unwrap_or_default();
    let mut out = String::new();
    for c in local.trim().to_lowercase().chars() {
        let c = if c.is_alphanumeric() || matches!(c, '.' | '_') { c } else { '-' };
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    let out: String = out.trim_matches(['-', '.']).chars().take(64).collect();
    if out.is_empty() {
        "listener".into()
    } else {
        out
    }
}

/// The account a person signs in to. `link_to` is the signed-in account that
/// is connecting this identity to itself.
pub async fn admit(
    db: &Database,
    settings: &Settings,
    groups: &Groups,
    person: &Person,
    link_to: Option<i64>,
) -> Result<AuthUser, Refused> {
    if db.needs_setup().await? {
        return Err(Refused::NotSetUp);
    }
    let have = person.groups.as_deref();
    if !groups.allowed.is_empty() && !have.is_some_and(|h| in_one_of(h, &groups.allowed)) {
        return Err(Refused::Group);
    }

    let owner = db.identity_owner(&person.id).await?;
    let user_id = match (link_to, owner) {
        (Some(me), Some(owner)) if me != owner => return Err(Refused::Taken),
        (_, Some(owner)) => owner,
        (Some(me), None) => match db.link_identity(me, &person.id).await? {
            Linked::Yes => me,
            Linked::Taken => return Err(Refused::Taken),
        },
        (None, None) => first_time(db, settings, person).await?,
    };
    // After the lookup, so a disabled account can't be told from a missing one
    // by anybody but its own owner.
    let user = db.active_user(user_id).await?.ok_or(Refused::Disabled)?;
    db.touch_identity(&person.id).await?;

    if !groups.admin.is_empty() {
        match have {
            Some(h) => {
                let admin = in_one_of(h, &groups.admin);
                if db.sync_role(user_id, admin).await? {
                    tracing::info!(
                        "🔑 {} {} an admin: their groups at the provider say so",
                        user.username,
                        if admin { "is now" } else { "is no longer" }
                    );
                }
            }
            None => tracing::warn!(
                "🔑 Admin groups are set, and the provider sent no groups for {}. Their role was \
                 left as it is",
                user.username
            ),
        }
    }
    db.active_user(user_id).await?.ok_or(Refused::Disabled)
}

/// Somebody whose identity nobody here has.
async fn first_time(db: &Database, s: &Settings, person: &Person) -> Result<i64, Refused> {
    let who = &person.id;
    if let Some(email) =
        who.email.as_deref().filter(|_| s.auto_link_by_verified_email && who.email_verified)
    {
        if let Some(id) = db.user_by_verified_email(email).await? {
            if db.link_identity(id, who).await? == Linked::Yes {
                tracing::info!(
                    "🔑 Connected a {} sign-in to user {id} by email",
                    who.provider_type
                );
                return Ok(id);
            }
        }
    }
    if !s.allow_signup {
        return Err(Refused::NoAccount);
    }
    let name = username_from(person);
    let id = db.create_external_user(&name, person.display_name.as_deref(), who).await?;
    tracing::info!("🔑 New account for a first {} sign-in: user {id}", who.provider_type);
    Ok(id)
}

/// A PEM file's certificates, or why there are none.
fn certificates(path: &str) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, String> {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let certs: Result<Vec<_>, _> = CertificateDer::pem_file_iter(path)
        .and_then(Iterator::collect)
        .map_err(|e| format!("The certificate file {path} can't be read: {e}"));
    let certs = certs?;
    if certs.is_empty() {
        return Err(format!("The certificate file {path} holds no certificate"));
    }
    Ok(certs)
}

/// Whether `s` is a path on this site and nothing a browser reads as another.
pub fn is_local_path(s: &str) -> bool {
    s.starts_with('/')
        && !s.starts_with("//")
        && !s.contains('\\')
        && !s.chars().any(char::is_control)
        && s.len() <= 2048
}

#[cfg(test)]
mod tests;
